/* Host side: a wl_subsurface under the GPUI window that VLC renders into.
 *
 * All Wayland objects created here live on a private event queue of GPUI's
 * own wl_display connection, so GPUI's dispatcher never sees them.
 */
#include <math.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>

#include <wayland-client.h>
#include "viewporter-client-protocol.h"

#include <vlc_common.h>
#include <vlc_variables.h>
#include <vlc_vout_window.h>

#include "gv_surface.h"

struct gv_host {
    struct gv_surface pub; /* must be first */

    struct wl_event_queue *queue;
    struct wl_registry *registry;
    struct wl_compositor *compositor;
    struct wl_subcompositor *subcompositor;
    struct wp_viewporter *viewporter;

    struct wl_subsurface *subsurface;
    struct wp_viewport *viewport;

    /* Container rectangle given by the UI, parent surface-local coords. */
    double cx, cy, cw, ch, scale;
    /* Current surface rectangle (the picture, fitted into the container). */
    int x, y, lw, lh;

    void (*wake)(void *);
    void *wake_data;
};

static void registry_global(void *data, struct wl_registry *reg, uint32_t name,
                            const char *iface, uint32_t version)
{
    struct gv_host *h = data;
    (void) version;

    if (!strcmp(iface, wl_compositor_interface.name))
        h->compositor = wl_registry_bind(reg, name, &wl_compositor_interface, 1);
    else if (!strcmp(iface, wl_subcompositor_interface.name))
        h->subcompositor =
            wl_registry_bind(reg, name, &wl_subcompositor_interface, 1);
    else if (!strcmp(iface, wp_viewporter_interface.name))
        h->viewporter = wl_registry_bind(reg, name, &wp_viewporter_interface, 1);
}

static void registry_global_remove(void *data, struct wl_registry *reg,
                                   uint32_t name)
{
    (void) data; (void) reg; (void) name;
}

static const struct wl_registry_listener registry_listener = {
    registry_global, registry_global_remove,
};

void gv_surface_destroy(struct gv_surface *s);

static void video_opened(struct gv_surface *s);

struct gv_surface *gv_surface_create(struct wl_display *display,
                                     struct wl_surface *parent,
                                     void (*wake)(void *), void *wake_data)
{
    struct gv_host *h = calloc(1, sizeof (*h));
    if (h == NULL)
        return NULL;

    h->pub.display = display;
    h->pub.video_opened = video_opened;
    h->wake = wake;
    h->wake_data = wake_data;
    pthread_mutex_init(&h->pub.lock, NULL);
    h->queue = wl_display_create_queue(display);

    struct wl_display *wrapper = wl_proxy_create_wrapper(display);
    wl_proxy_set_queue((struct wl_proxy *) wrapper, h->queue);
    h->registry = wl_display_get_registry(wrapper);
    wl_proxy_wrapper_destroy(wrapper);

    wl_registry_add_listener(h->registry, &registry_listener, h);
    if (wl_display_roundtrip_queue(display, h->queue) < 0
     || !h->compositor || !h->subcompositor || !h->viewporter) {
        gv_surface_destroy(&h->pub);
        return NULL;
    }

    h->pub.surface = wl_compositor_create_surface(h->compositor);
    h->subsurface = wl_subcompositor_get_subsurface(h->subcompositor,
                                                    h->pub.surface, parent);
    /* Below the UI: GPUI leaves a transparent hole and can draw over video. */
    wl_subsurface_place_below(h->subsurface, parent);
    /* VLC's presentation clock drives this surface, not GPUI's frames. */
    wl_subsurface_set_desync(h->subsurface);

    /* All input goes to the GPUI surface. */
    struct wl_region *empty = wl_compositor_create_region(h->compositor);
    wl_surface_set_input_region(h->pub.surface, empty);
    wl_region_destroy(empty);

    /* VLC renders at buffer-pixel size; the viewport maps that onto the
     * logical rectangle, which keeps output 1:1 at any (fractional) scale. */
    h->viewport = wp_viewporter_get_viewport(h->viewporter, h->pub.surface);

    wl_display_flush(display);
    return &h->pub;
}

/* Publish the surface on a libvlc_media_player_t (a vlc_object_t in 3.0), the
 * same way libvlc_media_player_set_xwindow() publishes "drawable-xid". */
void gv_surface_attach(struct gv_surface *s, void *media_player)
{
    vlc_object_t *obj = media_player;

    var_Create(obj, GV_SURFACE_VAR, VLC_VAR_ADDRESS);
    var_SetAddress(obj, GV_SURFACE_VAR, s);
    /* Only our window provider: never fall back to a window of VLC's own. */
    var_Create(obj, "window", VLC_VAR_STRING);
    var_SetString(obj, "window", "gpui");
}

/* Fit the surface to the picture inside the container.  Lock held.
 *
 * VLC 3's Wayland GL output sizes its buffer to the placed picture rather
 * than to the window, so the surface must be exactly the picture rectangle;
 * the letterbox bars around it belong to the UI.  Returns true if the parent
 * surface must be committed for the change to take effect. */
static bool relayout(struct gv_host *h)
{
    struct gv_surface *s = &h->pub;
    double w = h->cw, ht = h->ch;
    bool parent_dirty = false;

    if (w < 1. || ht < 1.)
        return false;
    if (s->video_w != 0 && s->video_h != 0) {
        if (w * s->video_h <= ht * s->video_w)
            ht = w * s->video_h / s->video_w;
        else
            w = ht * s->video_w / s->video_h;
    }

    int lw = (int) lround(w), lh = (int) lround(ht);
    if (lw < 1) lw = 1;
    if (lh < 1) lh = 1;
    int x = (int) lround(h->cx + (h->cw - w) / 2.);
    int y = (int) lround(h->cy + (h->ch - ht) / 2.);

    if (x != h->x || y != h->y) {
        h->x = x;
        h->y = y;
        wl_subsurface_set_position(h->subsurface, x, y);
        parent_dirty = true;
    }
    if (lw != h->lw || lh != h->lh) {
        h->lw = lw;
        h->lh = lh;
        /* Applied by VLC's next buffer commit. */
        wp_viewport_set_destination(h->viewport, lw, lh);
    }

    unsigned pw = (unsigned) lround(w * h->scale);
    unsigned ph = (unsigned) lround(ht * h->scale);
    if (pw < 1) pw = 1;
    if (ph < 1) ph = 1;
    if (pw != s->width || ph != s->height) {
        s->width = pw;
        s->height = ph;
        if (s->wnd != NULL)
            vout_window_ReportSize(s->wnd, pw, ph);
    }
    wl_display_flush(s->display);
    return parent_dirty;
}

/* Called from VLC's video output thread (lock held). */
static void video_opened(struct gv_surface *s)
{
    struct gv_host *h = (struct gv_host *) s;

    relayout(h);
    if (h->wake != NULL)
        h->wake(h->wake_data); /* have the UI repaint (and commit) */
}

/* Set the container rectangle, in parent surface-local (logical) coordinates.
 * The resulting picture rectangle is written to out[4] (x, y, w, h).  Returns
 * true if the parent surface must be committed for a move to take effect. */
bool gv_surface_set_container(struct gv_surface *s, double x, double y,
                              double w, double h, double scale, int out[4])
{
    struct gv_host *host = (struct gv_host *) s;

    pthread_mutex_lock(&s->lock);
    host->cx = x;
    host->cy = y;
    host->cw = w;
    host->ch = h;
    host->scale = scale;
    bool parent_dirty = relayout(host);
    out[0] = host->x;
    out[1] = host->y;
    out[2] = host->lw;
    out[3] = host->lh;
    pthread_mutex_unlock(&s->lock);

    /* Drop events (wl_surface.enter/leave...) accumulated on our queue. */
    wl_display_dispatch_queue_pending(s->display, host->queue);
    return parent_dirty;
}

/* Only call once no VLC video output uses the surface any more. */
void gv_surface_destroy(struct gv_surface *s)
{
    struct gv_host *h = (struct gv_host *) s;

    if (h->viewport) wp_viewport_destroy(h->viewport);
    if (h->subsurface) wl_subsurface_destroy(h->subsurface);
    if (h->pub.surface) wl_surface_destroy(h->pub.surface);
    if (h->viewporter) wp_viewporter_destroy(h->viewporter);
    if (h->subcompositor) wl_subcompositor_destroy(h->subcompositor);
    if (h->compositor) wl_compositor_destroy(h->compositor);
    if (h->registry) wl_registry_destroy(h->registry);
    wl_display_flush(h->pub.display);
    wl_event_queue_destroy(h->queue);
    pthread_mutex_destroy(&h->pub.lock);
    free(h);
}
