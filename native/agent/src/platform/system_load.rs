//! 跨平台系统 CPU 与内存总占用采样（零新增第三方依赖）。
//!
//! - Windows：`GetSystemTimes` + `GlobalMemoryStatusEx`（`windows-sys`）
//! - Linux：读取 `/proc/stat` 与 `/proc/meminfo`（纯 std，零 unsafe）
//! - macOS：`host_statistics(HOST_CPU_LOAD_INFO)`、`host_statistics64(HOST_VM_INFO64)` 与
//!   `sysctlbyname("hw.memsize")`（最小 Mach / libc FFI）
//!
//! CPU 占用始终基于两次采样之间的增量计算，首次采样只建立基线并返回 `cpu_percent: None`。

/// 单次系统负载采样结果（百分比 `0..=100`）。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SystemLoadSample {
    pub cpu_percent: Option<u8>,
    pub memory_percent: Option<u8>,
}

/// CPU 累计时钟计数快照（平台无关抽象，便于增量计算与单测）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CpuTicks {
    idle: u64,
    total: u64,
}

impl CpuTicks {
    /// 计算相邻两次采样间的 CPU 占用百分比（`0..=100`）。
    /// 计数未增长或发生回绕时返回 `None`。
    fn usage_percent(prev: Self, curr: Self) -> Option<u8> {
        let delta_total = curr.total.checked_sub(prev.total)?;
        if delta_total == 0 {
            return None;
        }
        let delta_idle = curr.idle.saturating_sub(prev.idle).min(delta_total);
        let busy = delta_total.saturating_sub(delta_idle);
        let pct = busy.saturating_mul(100) / delta_total;
        Some(pct.min(100) as u8)
    }
}

/// 有状态的跨平台系统负载采样器（非持久、纯内存）。
#[derive(Debug, Default)]
pub(crate) struct SystemLoadSampler {
    prev_cpu: Option<CpuTicks>,
}

impl SystemLoadSampler {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self { prev_cpu: None }
    }

    /// 重置 CPU 采样基线（例如系统从休眠唤醒或空闲挂起后重新开始监测）。
    pub(crate) fn reset(&mut self) {
        self.prev_cpu = None;
    }

    /// 采集一次系统 CPU 与内存占用。首次调用只记录 CPU 基线，`cpu_percent` 为 `None`。
    pub(crate) fn sample(&mut self) -> SystemLoadSample {
        let cpu_percent = read_cpu_ticks().and_then(|curr| {
            let prev = self.prev_cpu.replace(curr);
            prev.and_then(|p| CpuTicks::usage_percent(p, curr))
        });
        let memory_percent = read_memory_percent();
        SystemLoadSample {
            cpu_percent,
            memory_percent,
        }
    }
}

#[cfg(windows)]
fn read_cpu_ticks() -> Option<CpuTicks> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
    }

    let mut idle = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut kernel = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut user = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: 三个出参均为本函数栈上已初始化的有效可写 `FILETIME`，仅在返回值非零后读取。
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return None;
    }
    let idle_ticks = filetime_to_u64(idle);
    // Win32 `GetSystemTimes` 契约：kernel 时间已包含 idle 时间，因此总时间 = kernel + user。
    let total_ticks = filetime_to_u64(kernel).saturating_add(filetime_to_u64(user));
    Some(CpuTicks {
        idle: idle_ticks,
        total: total_ticks,
    })
}

#[cfg(windows)]
fn read_memory_percent() -> Option<u8> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: `status` 为本函数栈上完整初始化的 `MEMORYSTATUSEX`，`dwLength` 已按 Win32 契约写入结构体字节数。
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 {
        return None;
    }
    Some(status.dwMemoryLoad.min(100) as u8)
}

#[cfg(target_os = "linux")]
fn read_cpu_ticks() -> Option<CpuTicks> {
    let content = std::fs::read_to_string("/proc/stat").ok()?;
    parse_linux_proc_stat(&content)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_stat(content: &str) -> Option<CpuTicks> {
    let line = content.lines().find(|l| l.starts_with("cpu "))?;
    let mut fields = line.split_whitespace().skip(1);
    let user: u64 = fields.next()?.parse().ok()?;
    let nice: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    let idle: u64 = fields.next()?.parse().ok()?;
    let iowait: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let irq: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let softirq: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let steal: u64 = fields.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let idle_all = idle.saturating_add(iowait);
    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle_all)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    Some(CpuTicks {
        idle: idle_all,
        total,
    })
}

#[cfg(target_os = "linux")]
fn read_memory_percent() -> Option<u8> {
    let content = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_linux_proc_meminfo(&content)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_meminfo(content: &str) -> Option<u8> {
    let mut total_kb: Option<u64> = None;
    let mut available_kb: Option<u64> = None;
    let mut free_kb: Option<u64> = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            available_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        } else if let Some(rest) = line.strip_prefix("MemFree:") {
            free_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok());
        }
    }
    let total = total_kb.filter(|&v| v > 0)?;
    let avail = available_kb.or(free_kb)?;
    let used = total.saturating_sub(avail.min(total));
    Some((used.saturating_mul(100) / total).min(100) as u8)
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::{c_char, c_int, c_uint, c_void};

    pub(super) const HOST_CPU_LOAD_INFO: c_int = 3;
    pub(super) const HOST_CPU_LOAD_INFO_COUNT: c_uint = 4;
    pub(super) const HOST_VM_INFO64: c_int = 4;
    pub(super) const HOST_VM_INFO64_COUNT: c_uint =
        (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<c_int>()) as c_uint;
    pub(super) const KERN_SUCCESS: c_int = 0;

    /// 对应 macOS `<mach/vm_statistics.h>` 中的 `vm_statistics64_data_t`。
    #[repr(C)]
    #[derive(Default)]
    pub(super) struct VmStatistics64 {
        pub free_count: u32,
        pub active_count: u32,
        pub inactive_count: u32,
        pub wire_count: u32,
        pub zero_fill_count: u64,
        pub reactivations: u64,
        pub pageins: u64,
        pub pageouts: u64,
        pub faults: u64,
        pub cow_faults: u64,
        pub lookups: u64,
        pub hits: u64,
        pub purges: u64,
        pub purgeable_count: u32,
        pub speculative_count: u32,
        pub decompressions: u64,
        pub compressions: u64,
        pub swapins: u64,
        pub swapouts: u64,
        pub compressor_page_count: u32,
        pub throttled_count: u32,
        pub external_page_count: u32,
        pub internal_page_count: u32,
        pub total_uncompressed_pages_in_compressor: u64,
    }

    // SAFETY: macOS libSystem（Mach / BSD）公开稳定 ABI 符号，仅声明本模块实际调用的函数。
    unsafe extern "C" {
        pub(super) fn mach_host_self() -> c_uint;
        pub(super) fn host_statistics(
            host_priv: c_uint,
            flavor: c_int,
            host_info_out: *mut c_int,
            host_info_out_cnt: *mut c_uint,
        ) -> c_int;
        pub(super) fn host_statistics64(
            host_priv: c_uint,
            flavor: c_int,
            host_info_out: *mut c_int,
            host_info_out_cnt: *mut c_uint,
        ) -> c_int;
        pub(super) fn sysctlbyname(
            name: *const c_char,
            oldp: *mut c_void,
            oldlenp: *mut usize,
            newp: *const c_void,
            newlen: usize,
        ) -> c_int;
        pub(super) fn sysconf(name: c_int) -> isize;
    }

    pub(super) const SC_PAGESIZE: c_int = 29;
}

#[cfg(target_os = "macos")]
fn read_cpu_ticks() -> Option<CpuTicks> {
    use macos_ffi::{HOST_CPU_LOAD_INFO, HOST_CPU_LOAD_INFO_COUNT, KERN_SUCCESS};

    let mut cpu_ticks = [0u32; 4];
    let mut count = HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: `mach_host_self()` 返回当前主机发送端口，无前置条件；
    // `cpu_ticks` 为栈上 4 个 `u32`（与 `HOST_CPU_LOAD_INFO_COUNT == 4` 等长），仅在返回 `KERN_SUCCESS` 后读取。
    let kr = unsafe {
        macos_ffi::host_statistics(
            macos_ffi::mach_host_self(),
            HOST_CPU_LOAD_INFO,
            cpu_ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };
    if kr != KERN_SUCCESS || count < HOST_CPU_LOAD_INFO_COUNT {
        return None;
    }
    // macOS CPU_STATE_USER=0, CPU_STATE_SYSTEM=1, CPU_STATE_IDLE=2, CPU_STATE_NICE=3
    let user = u64::from(cpu_ticks[0]);
    let system = u64::from(cpu_ticks[1]);
    let idle = u64::from(cpu_ticks[2]);
    let nice = u64::from(cpu_ticks[3]);
    let total = user
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(nice);
    Some(CpuTicks { idle, total })
}

#[cfg(target_os = "macos")]
fn read_memory_percent() -> Option<u8> {
    use macos_ffi::{
        HOST_VM_INFO64, HOST_VM_INFO64_COUNT, KERN_SUCCESS, SC_PAGESIZE, VmStatistics64,
    };

    let mut total_bytes: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    let name = c"hw.memsize";
    // SAFETY: `name` 为以 NUL 结尾的静态 C 字符串，`total_bytes` 与 `len` 均为栈上有效可写变量。
    let rc = unsafe {
        macos_ffi::sysctlbyname(
            name.as_ptr(),
            (&mut total_bytes as *mut u64).cast(),
            &mut len,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 || total_bytes == 0 {
        return None;
    }

    // SAFETY: `sysconf(_SC_PAGESIZE)` 无前置条件，返回失败时为负数。
    let page_size_raw = unsafe { macos_ffi::sysconf(SC_PAGESIZE) };
    let page_size = u64::try_from(page_size_raw).ok().filter(|&v| v > 0)?;

    let mut vm = VmStatistics64::default();
    let mut count = HOST_VM_INFO64_COUNT;
    // SAFETY: `vm` 为完整初始化的 `VmStatistics64`，`count` 与其 `c_int` 长度一致，仅在 `KERN_SUCCESS` 后读取。
    let kr = unsafe {
        macos_ffi::host_statistics64(
            macos_ffi::mach_host_self(),
            HOST_VM_INFO64,
            (&mut vm as *mut VmStatistics64).cast(),
            &mut count,
        )
    };
    if kr != KERN_SUCCESS {
        return None;
    }

    // 与 macOS Activity Monitor 口径一致：已用内存 ≈ active + wired + compressed（排除可回收文件缓存）。
    let used_pages = u64::from(vm.active_count)
        .saturating_add(u64::from(vm.wire_count))
        .saturating_add(u64::from(vm.compressor_page_count));
    let used_bytes = used_pages.saturating_mul(page_size).min(total_bytes);
    Some((used_bytes.saturating_mul(100) / total_bytes).min(100) as u8)
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn read_cpu_ticks() -> Option<CpuTicks> {
    None
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn read_memory_percent() -> Option<u8> {
    None
}

#[cfg(test)]
mod tests {
    use super::{CpuTicks, SystemLoadSampler, parse_linux_proc_meminfo, parse_linux_proc_stat};

    #[test]
    fn cpu_usage_percent_handles_normal_idle_and_zero_delta() {
        let a = CpuTicks {
            idle: 100,
            total: 200,
        };
        let b = CpuTicks {
            idle: 120,
            total: 300,
        };
        assert_eq!(CpuTicks::usage_percent(a, b), Some(80));
        assert_eq!(CpuTicks::usage_percent(b, b), None);
        assert_eq!(CpuTicks::usage_percent(b, a), None);
    }

    #[test]
    fn linux_proc_parsers_extract_expected_values() {
        let stat = "cpu  100 10 40 800 50 0 0 0 0 0\ncpu0 50 5 20 400 25 0 0 0 0 0\n";
        let ticks = parse_linux_proc_stat(stat).expect("cpu line");
        assert_eq!(ticks.idle, 850);
        assert_eq!(ticks.total, 1000);

        let meminfo = "MemTotal:       16000000 kB\nMemFree:         2000000 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(parse_linux_proc_meminfo(meminfo), Some(75));
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn sampler_returns_valid_readings_on_second_sample() {
        let mut sampler = SystemLoadSampler::new();
        let first = sampler.sample();
        assert!(first.cpu_percent.is_none());
        assert!(first.memory_percent.is_some_and(|p| p <= 100));
        std::thread::sleep(std::time::Duration::from_millis(20));
        let second = sampler.sample();
        assert!(second.cpu_percent.is_none_or(|p| p <= 100));
    }
}
