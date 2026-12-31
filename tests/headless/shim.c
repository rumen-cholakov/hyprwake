/* cage advertises xdg_wm_base v5; aquamarine binds v6. wlroots supports it. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
void *wlr_xdg_shell_create(void *display, uint32_t version) {
	void *(*real)(void *, uint32_t) = dlsym(RTLD_NEXT, "wlr_xdg_shell_create");
	return real(display, version < 6 ? 6 : version);
}

/* Without a GPU there is vgem. Mesa in software can allocate on its card node
 * only, while wlroots insists on a render node and aquamarine looks for one. */
static int card(void) {
	const char *node = getenv("WLR_RENDER_DRM_DEVICE");
	return node && strstr(node, "/card");
}
int drmGetNodeTypeFromFd(int fd) {
	int (*real)(int) = dlsym(RTLD_NEXT, "drmGetNodeTypeFromFd");
	return card() ? 2 /* DRM_NODE_RENDER */ : real(fd);
}
char *drmGetRenderDeviceNameFromFd(int fd) {
	char *(*real)(int) = dlsym(RTLD_NEXT, "drmGetRenderDeviceNameFromFd");
	return card() ? NULL : real(fd);
}
