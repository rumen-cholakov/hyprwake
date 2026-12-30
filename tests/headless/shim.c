/* cage advertises xdg_wm_base v5; aquamarine binds v6. wlroots supports it. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
void *wlr_xdg_shell_create(void *display, uint32_t version) {
	void *(*real)(void *, uint32_t) = dlsym(RTLD_NEXT, "wlr_xdg_shell_create");
	return real(display, version < 6 ? 6 : version);
}
