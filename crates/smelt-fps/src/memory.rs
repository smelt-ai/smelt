//! 采集进程私有脏内存（而非含共享库只读页的 RSS），与系统活动监视器口径一致。

#[cfg_attr(target_os = "macos", path = "memory/macos.rs")]
#[cfg_attr(target_os = "windows", path = "memory/windows.rs")]
#[cfg_attr(target_os = "linux", path = "memory/linux.rs")]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    path = "memory/unsupported.rs"
)]
mod platform;

pub(crate) struct MemoryProbe(platform::Probe);

impl MemoryProbe {
    pub(crate) fn new() -> Option<Self> {
        platform::Probe::new().map(Self)
    }

    pub(crate) fn sample(&mut self) -> Option<u64> {
        self.0.sample()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BALLAST: usize = 64 * 1024 * 1024;

    #[test]
    fn a_reading_follows_what_the_process_allocates_in_bytes() {
        let Some(mut probe) = MemoryProbe::new() else {
            return;
        };
        let Some(before) = probe.sample() else {
            return;
        };

        // 逐页触发缺页，确保操作系统将保留页计入私有内存计数器。
        let mut ballast = vec![0u8; BALLAST];
        for page in ballast.chunks_mut(4096) {
            page[0] = 1;
        }

        let after = probe.sample().expect("the probe just answered");
        std::hint::black_box(&ballast);

        assert!(
            after.saturating_sub(before) > BALLAST as u64 / 2,
            "{before} -> {after} did not follow {BALLAST} bytes of ballast"
        );
    }
}
