/* Shared between the host application (gv_host.c, linked into the Rust binary)
 * and the VLC "vout window" plugin (gpui_window_plugin.c, loaded by libvlc).
 *
 * The host owns a wl_subsurface stacked below the GPUI window surface.  The
 * plugin hands that surface to VLC as its output window, so VLC's own Wayland
 * EGL video output (and its VA-API interop) presents straight to the
 * compositor.  No frame ever passes through the application.
 */
#ifndef GV_SURFACE_H
#define GV_SURFACE_H

#include <pthread.h>

struct wl_display;
struct wl_surface;
struct vout_window_t;

/* Name of the VLC object variable (type address) carrying a gv_surface. */
#define GV_SURFACE_VAR "gpui-video-surface"

struct gv_surface {
    struct wl_display *display;
    struct wl_surface *surface;  /* the video surface VLC renders into */

    pthread_mutex_t lock;        /* protects everything below */
    struct vout_window_t *wnd;   /* VLC window currently bound, or NULL */
    unsigned width, height;      /* surface size in buffer pixels */
    unsigned video_w, video_h;   /* display size of the video, 0 if unknown */

    /* Host hook, called by the plugin with the lock held once video_w/h are
     * known, so the host can fit the surface to the picture (updating
     * width/height) before VLC creates its output. */
    void (*video_opened)(struct gv_surface *);
};

#endif
