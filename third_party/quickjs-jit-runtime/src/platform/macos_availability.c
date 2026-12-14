// Keep Apple availability attributes at the C boundary: Rust extern declarations
// alone create strong imports, including for policies the host never selects.
#include <errno.h>
#include <pthread.h>
#include <stdlib.h>

int qjs_macos_write_supported(void) {
    if (__builtin_available(macOS 11.0, *)) {
        return pthread_jit_write_protect_supported_np();
    }
    return 0;
}

void qjs_macos_write_protect(int enabled) {
    if (__builtin_available(macOS 11.0, *)) {
        pthread_jit_write_protect_np(enabled);
        return;
    }
    // The allocator must reject unsupported write protection before publishing.
    abort();
}

int qjs_macos_write_callback(pthread_jit_write_callback_t callback, void *context) {
    if (__builtin_available(macOS 11.4, *)) {
        return pthread_jit_write_with_callback_np(callback, context);
    }
    return ENOTSUP;
}
