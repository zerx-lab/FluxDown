// check-runtimes.sh 的探针：让核心与 NSH 各触发一次 panic，确认都被自己的捕获点接住。
// 参数：NSH 的 MainThreadTask::run 与 std::panicking::begin_panic::<&str> 的链接地址。
#include <mach-o/dyld.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

// --- 核心：UniFFI 导出函数的公开约定（见生成的 fluxdown_mobileFFI.h）---

typedef struct {
  uint64_t capacity;
  uint64_t len;
  uint8_t *data;
} RustBuffer;

typedef struct {
  int8_t code;
  RustBuffer error;
} RustCallStatus;

enum { CALL_PANICKED = 2 };

void ffi_fluxdown_mobile_rustbuffer_free(RustBuffer buffer, RustCallStatus *status);

static int core_catches_panic(void) {
  // 空指针配非零容量是文档写明会 panic 的输入。
  RustBuffer invalid = {.capacity = 1, .len = 0, .data = NULL};
  RustCallStatus status = {0};
  ffi_fluxdown_mobile_rustbuffer_free(invalid, &status);
  printf("核心：状态码 %d，%.*s\n", status.code, (int)status.error.len, (const char *)status.error.data);
  return status.code == CALL_PANICKED && status.error.len > 0;
}

// --- NSH：Box<dyn FnOnce()> 与 &'static Location 的内存布局 ---

typedef struct {
  void (*drop)(void *);
  size_t size;
  size_t align;
  void (*call_once)(void *);
} FnOnceVTable;

typedef struct {
  const char *file;
  size_t file_len;
  uint32_t line;
  uint32_t column;
} Location;

typedef void (*RunTask)(void *closure, const FnOnceVTable *vtable);
typedef void (*BeginPanic)(const char *message, size_t len, const Location *location) __attribute__((noreturn));

static BeginPanic begin_panic;
static int entered;

static void panicking_task(void *closure) {
  (void)closure;
  static const char message[] = "probe";
  static const char file[] = "check-runtimes.c";
  static const Location location = {file, sizeof file, 1, 1};
  entered = 1;
  begin_panic(message, sizeof message - 1, &location);
}

static int nsh_catches_panic(RunTask run) {
  static const FnOnceVTable vtable = {.drop = NULL, .size = 0, .align = 1, .call_once = panicking_task};
  // 接不住就不会返回：展开失败时 Rust 直接中止进程。
  run((void *)1, &vtable);
  printf("NSH：panic 已接住\n");
  return entered;
}

int main(int argc, char **argv) {
  if (argc != 3) {
    fprintf(stderr, "usage: probe <MainThreadTask::run> <begin_panic>\n");
    return 64;
  }
  setbuf(stdout, NULL);
  uint64_t slide = (uint64_t)_dyld_get_image_vmaddr_slide(0);
  RunTask run = (RunTask)(strtoull(argv[1], NULL, 16) + slide);
  begin_panic = (BeginPanic)(strtoull(argv[2], NULL, 16) + slide);

  // 交替两轮：先后次序与展开缓存都不应影响结果。
  for (int round = 0; round < 2; round++) {
    if (!core_catches_panic() || !nsh_catches_panic(run)) return 1;
  }
  printf("两个运行时的 panic 都能正常展开\n");
  return 0;
}
