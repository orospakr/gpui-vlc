/* VLC 3.0 "vout window" provider that embeds video into a Wayland surface
 * supplied by the host application.
 *
 * libvlc 3 has no public API for embedding into a wl_surface (only X11, Win32
 * and macOS handles), but internally a Wayland window is a first-class window
 * type: this is exactly how VLC's own Qt interface embeds video on Wayland.
 * This module does the same for our host.
 */
#define MODULE_STRING "gpui_window"

#include <stdarg.h>

#include <vlc_common.h>
#include <vlc_plugin.h>
#include <vlc_vout_window.h>

#include "gv_surface.h"

static int Control(vout_window_t *wnd, int query, va_list ap)
{
    (void) wnd; (void) ap;

    switch (query) {
        /* The host lays the surface out; VLC follows the reported size. */
        case VOUT_WINDOW_SET_SIZE:
        case VOUT_WINDOW_SET_STATE:
        case VOUT_WINDOW_SET_FULLSCREEN:
        case VOUT_WINDOW_HIDE_MOUSE:
            return VLC_SUCCESS;
        default:
            return VLC_EGENERIC;
    }
}

static int Open(vout_window_t *wnd, const vout_window_cfg_t *cfg)
{
    if (cfg->type != VOUT_WINDOW_TYPE_INVALID
     && cfg->type != VOUT_WINDOW_TYPE_WAYLAND)
        return VLC_EGENERIC;

    struct gv_surface *s = var_InheritAddress(wnd, GV_SURFACE_VAR);
    if (s == NULL)
        return VLC_EGENERIC;

    unsigned width, height;

    pthread_mutex_lock(&s->lock);
    if (s->wnd != NULL) {
        pthread_mutex_unlock(&s->lock);
        msg_Err(wnd, "video surface already in use");
        return VLC_EGENERIC;
    }
    s->wnd = wnd;
    s->video_w = cfg->width;
    s->video_h = cfg->height;
    s->video_opened(s);
    width = s->width;
    height = s->height;
    pthread_mutex_unlock(&s->lock);

    wnd->type = VOUT_WINDOW_TYPE_WAYLAND;
    wnd->handle.wl = s->surface;
    wnd->display.wl = s->display;
    wnd->control = Control;
    wnd->sys = (void *) s;

    if (width != 0 && height != 0)
        vout_window_ReportSize(wnd, width, height);
    return VLC_SUCCESS;
}

static void Close(vout_window_t *wnd)
{
    struct gv_surface *s = (void *) wnd->sys;

    pthread_mutex_lock(&s->lock);
    s->wnd = NULL;
    pthread_mutex_unlock(&s->lock);
}

vlc_module_begin()
    set_shortname("GPUI window")
    set_description("Video embedded in a host-provided Wayland surface")
    set_category(CAT_VIDEO)
    set_subcategory(SUBCAT_VIDEO_VOUT)
    set_capability("vout window", 0) /* only when asked for: --window=gpui */
    set_callbacks(Open, Close)
    add_shortcut("gpui")
vlc_module_end()
