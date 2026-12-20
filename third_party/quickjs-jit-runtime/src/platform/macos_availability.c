// Keep Apple availability attributes at the C boundary: Rust extern declarations
// alone create strong imports, including for policies the host never selects.
//
// The SDK marks these functions as introduced after the deployment floor, so
// clang emits weak imports and dyld binds them to NULL on older macOS. Test the
// address instead of using __builtin_available: that lowers to
// __isPlatformVersionAtLeast from compiler-rt, which rustc does not link.
#include <errno.h>
#include <pthread.h>
#include <stdlib.h>

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability"
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
#pragma clang diagnostic ignored "-Wtautological-pointer-compare"
#pragma clang diagnostic ignored "-Wpointer-bool-conversion"

int qjs_macos_write_supported(void) {
    if (pthread_jit_write_protect_supported_np != NULL && pthread_jit_write_protect_np != NULL) {
        return pthread_jit_write_protect_supported_np();
    }
    return 0;
}

void qjs_macos_write_protect(int enabled) {
    if (pthread_jit_write_protect_np != NULL) {
        pthread_jit_write_protect_np(enabled);
        return;
    }
    // The allocator must reject unsupported write protection before publishing.
    abort();
}

int qjs_macos_write_callback(pthread_jit_write_callback_t callback, void *context) {
    if (pthread_jit_write_with_callback_np != NULL) {
        return pthread_jit_write_with_callback_np(callback, context);
    }
    return ENOTSUP;
}

#pragma clang diagnostic pop
