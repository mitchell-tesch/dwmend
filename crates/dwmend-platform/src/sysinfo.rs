//! CPU and memory use, for the bar.

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// Cumulative CPU time across all cores, in 100 ns ticks. Kernel time
/// includes idle time, as `GetSystemTimes` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

pub fn cpu_times() -> Option<CpuTimes> {
    let (mut idle, mut kernel, mut user) = Default::default();
    // SAFETY: the three out-params are valid FILETIMEs.
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Some(CpuTimes {
        idle: ticks(idle),
        kernel: ticks(kernel),
        user: ticks(user),
    })
}

/// How busy the CPU was between two samples, 0..=100.
pub fn cpu_percent(earlier: CpuTimes, later: CpuTimes) -> u8 {
    let idle = later.idle.saturating_sub(earlier.idle);
    let total =
        later.kernel.saturating_sub(earlier.kernel) + later.user.saturating_sub(earlier.user);
    if total == 0 {
        return 0;
    }
    let busy = total.saturating_sub(idle);
    ((busy * 100 + total / 2) / total).min(100) as u8
}

/// Physical memory in use, 0..=100.
pub fn memory_percent() -> Option<u8> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: status is a MEMORYSTATUSEX with dwLength set.
    unsafe { GlobalMemoryStatusEx(&mut status) }.ok()?;
    Some(status.dwMemoryLoad.min(100) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_is_the_busy_share_of_the_time_between_samples() {
        let at = |idle, kernel, user| CpuTimes { idle, kernel, user };
        // 1000 ticks passed (800 kernel, 200 user), 750 of them idle.
        assert_eq!(cpu_percent(at(0, 0, 0), at(750, 800, 200)), 25);
        assert_eq!(
            cpu_percent(at(10, 10, 10), at(10, 10, 10)),
            0,
            "no time passed"
        );
        assert_eq!(cpu_percent(at(0, 0, 0), at(0, 500, 500)), 100);
    }
}
