//! Measures how busy this computer is. Only Windows is measured.

use std::collections::BTreeMap;

/// One look at the computer. Everything that cannot be read is `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub gpu_percent: Option<f64>,
    pub gpu_memory_used: Option<u64>,
    pub gpu_memory_total: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub memory_free: Option<u64>,
    pub memory_total: Option<u64>,
    /// Graphics memory by process, on the adapter that the games use.
    pub games: BTreeMap<u32, u64>,
}

/// The computer's parts as its owner knows them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    pub gpu: Option<String>,
    pub gpu_memory: Option<u64>,
    pub memory: Option<u64>,
}

#[cfg(windows)]
pub use windows::{Monitor, parts};

#[cfg(not(windows))]
pub use other::{Monitor, parts};

#[cfg(not(windows))]
mod other {
    use super::{Parts, Sample};

    pub struct Monitor;

    impl Monitor {
        pub fn open() -> Option<Self> {
            None
        }

        pub fn sample(&mut self, _games: &[u32]) -> Sample {
            Sample::default()
        }
    }

    pub fn parts() -> Parts {
        Parts::default()
    }
}

/// What the system's counters say, by instance name.
#[cfg(any(windows, test))]
#[derive(Default)]
struct Counters {
    /// `pid_1234_luid_0x0_0xC5A1_phys_0_eng_0_engtype_3D`
    engines: Vec<(String, f64)>,
    /// `luid_0x0_0xC5A1_phys_0`
    adapters: Vec<(String, f64)>,
    /// `pid_1234_luid_0x0_0xC5A1_phys_0`
    processes: Vec<(String, f64)>,
}

#[cfg(any(windows, test))]
impl Counters {
    fn apply(&self, games: &[u32], sample: &mut Sample) {
        let process = |name: &str| -> Option<(u32, String)> {
            let (pid, adapter) = name.strip_prefix("pid_")?.split_once('_')?;
            Some((pid.parse().ok()?, adapter.to_owned()))
        };
        let own: Vec<_> = self
            .processes
            .iter()
            .filter_map(|(name, bytes)| process(name).map(|(pid, adapter)| (pid, adapter, *bytes as u64)))
            .filter(|(pid, ..)| games.contains(pid))
            .collect();
        // A computer can have two graphics cards, and the game picks one.
        let mut by_adapter = BTreeMap::<&str, u64>::new();
        for (_, adapter, bytes) in &own {
            *by_adapter.entry(adapter).or_default() += bytes;
        }
        let Some(adapter) = by_adapter.into_iter().max_by_key(|(_, bytes)| *bytes).map(|(name, _)| name)
        else {
            return;
        };
        for (pid, _, bytes) in own.iter().filter(|(_, name, _)| name == adapter) {
            *sample.games.entry(*pid).or_default() += bytes;
        }
        sample.gpu_memory_used =
            self.adapters.iter().find(|(name, _)| name == adapter).map(|(_, bytes)| *bytes as u64);
        let mut load = BTreeMap::<&str, f64>::new();
        for (name, percent) in &self.engines {
            if let Some((_, engine)) = name.split_once(adapter).filter(|(_, e)| e.starts_with("_eng_")) {
                *load.entry(engine).or_default() += percent;
            }
        }
        sample.gpu_percent = load.into_values().reduce(f64::max).map(|p| p.min(100.0));
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use super::{Counters, Parts, Sample};
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::{
        Performance::{
            PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
            PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery,
            PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
        },
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_QWORD, RRF_RT_REG_SZ, RegGetValueW},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub struct Monitor {
        query: PDH_HQUERY,
        engines: PDH_HCOUNTER,
        adapters: PDH_HCOUNTER,
        processes: PDH_HCOUNTER,
        cpu: PDH_HCOUNTER,
        gpu_memory: Option<u64>,
    }

    // SAFETY: the handles belong to this value alone and are only used through
    // `&mut self`. PDH does not tie them to a thread.
    unsafe impl Send for Monitor {}

    impl Monitor {
        pub fn open() -> Option<Self> {
            let mut query = null_mut();
            // SAFETY: a null source means the live system. `query` is written on success.
            if unsafe { PdhOpenQueryW(null(), 0, &mut query) } != 0 {
                return None;
            }
            let mut monitor = Self {
                query,
                engines: null_mut(),
                adapters: null_mut(),
                processes: null_mut(),
                cpu: null_mut(),
                gpu_memory: parts().gpu_memory,
            };
            // A counter that this system does not have stays null and reads as empty.
            monitor.engines = monitor.counter(r"\GPU Engine(*)\Utilization Percentage");
            monitor.adapters = monitor.counter(r"\GPU Adapter Memory(*)\Dedicated Usage");
            monitor.processes = monitor.counter(r"\GPU Process Memory(*)\Dedicated Usage");
            monitor.cpu = monitor.counter(r"\Processor(_Total)\% Processor Time");
            // Loads are measured between two samples, and this is the first.
            // SAFETY: the query is open.
            unsafe { PdhCollectQueryData(monitor.query) };
            Some(monitor)
        }

        fn counter(&self, path: &str) -> PDH_HCOUNTER {
            let path = wide(path);
            let mut counter = null_mut();
            // SAFETY: the query is open, `path` ends in a zero and outlives the call.
            let status = unsafe { PdhAddEnglishCounterW(self.query, path.as_ptr(), 0, &mut counter) };
            if status == 0 { counter } else { null_mut() }
        }

        /// `games` are the processes to list.
        pub fn sample(&mut self, games: &[u32]) -> Sample {
            // SAFETY: the query is open.
            unsafe { PdhCollectQueryData(self.query) };
            let memory = memory();
            let mut sample = Sample {
                cpu_percent: read(self.cpu).first().map(|(_, percent)| *percent),
                gpu_memory_total: self.gpu_memory,
                memory_free: memory.map(|m| m.ullAvailPhys),
                memory_total: memory.map(|m| m.ullTotalPhys),
                ..Sample::default()
            };
            let counters = Counters {
                engines: read(self.engines),
                adapters: read(self.adapters),
                processes: read(self.processes),
            };
            counters.apply(games, &mut sample);
            sample
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            // SAFETY: the query is open and nothing uses it afterwards.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    /// Every instance of a counter with its value.
    fn read(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        if counter.is_null() {
            return Vec::new();
        }
        let (mut bytes, mut count) = (0u32, 0u32);
        // The list can grow between the two calls.
        for _ in 0..4 {
            let size = size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            // The names follow the items in the same buffer.
            let mut items = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (bytes as usize).div_ceil(size)];
            let buffer = if items.is_empty() { null_mut() } else { items.as_mut_ptr() };
            bytes = (items.len() * size) as u32;
            // SAFETY: `bytes` is the size of `buffer`, which is null only for zero.
            let status = unsafe {
                PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, buffer)
            };
            match status {
                PDH_MORE_DATA => continue,
                0 => {}
                _ => return Vec::new(),
            }
            let valid = [PDH_CSTATUS_VALID_DATA, PDH_CSTATUS_NEW_DATA];
            let items = items.iter().take(count as usize);
            return items
                .filter(|item| valid.contains(&item.FmtValue.CStatus))
                // SAFETY: the call succeeded, so the value is a double and the
                // name a string that ends in a zero, inside the buffer.
                .map(|item| unsafe { (text(item.szName), item.FmtValue.Anonymous.doubleValue) })
                .collect();
        }
        Vec::new()
    }

    /// # Safety
    /// `at` must point to a string that ends in a zero.
    unsafe fn text(at: *const u16) -> String {
        // SAFETY: the caller promises the end.
        let units = unsafe {
            let length = (0..).take_while(|i| *at.add(*i) != 0).count();
            std::slice::from_raw_parts(at, length)
        };
        String::from_utf16_lossy(units)
    }

    fn memory() -> Option<MEMORYSTATUSEX> {
        let mut status =
            MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: the structure carries its own size.
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
    }

    /// The graphics card with the most memory. Its driver writes both values
    /// into the registry, and no older way reports more than 4 GB.
    pub fn parts() -> Parts {
        const DISPLAYS: &str =
            r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
        let cards = (0..16).filter_map(|index| {
            let key = wide(&format!(r"{DISPLAYS}\{index:04}"));
            let mut bytes = 0u64;
            let mut size = size_of::<u64>() as u32;
            let value = wide("HardwareInformation.qwMemorySize");
            // SAFETY: both names end in a zero, and `size` is the size of `bytes`.
            let status = unsafe {
                RegGetValueW(
                    HKEY_LOCAL_MACHINE,
                    key.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_QWORD,
                    null_mut(),
                    (&raw mut bytes).cast(),
                    &mut size,
                )
            };
            (status == 0 && bytes > 0).then(|| (bytes, name(&key)))
        });
        let best = cards.max_by_key(|(bytes, _)| *bytes);
        Parts {
            gpu_memory: best.as_ref().map(|(bytes, _)| *bytes),
            gpu: best.and_then(|(_, name)| name),
            memory: memory().map(|m| m.ullTotalPhys),
        }
    }

    fn name(key: &[u16]) -> Option<String> {
        let value = wide("DriverDesc");
        let mut text = [0u16; 256];
        let mut size = size_of_val(&text) as u32;
        // SAFETY: both names end in a zero, and `size` is the size of `text`.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                text.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let end = text.iter().position(|c| *c == 0)?;
        (status == 0 && end > 0).then(|| String::from_utf16_lossy(&text[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_card_that_the_games_use() {
        let named = |list: &[(&str, f64)]| list.iter().map(|(n, v)| ((*n).to_owned(), *v)).collect();
        let counters = Counters {
            engines: named(&[
                ("pid_10_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 70.0),
                ("pid_11_luid_0x0_0xA_phys_0_eng_0_engtype_3D", 20.5),
                ("pid_10_luid_0x0_0xA_phys_0_eng_5_engtype_VideoEncode", 30.0),
                ("pid_99_luid_0x0_0xB_phys_0_eng_0_engtype_3D", 99.0),
            ]),
            adapters: named(&[("luid_0x0_0xB_phys_0", 9e9), ("luid_0x0_0xA_phys_0", 6e9)]),
            processes: named(&[
                ("pid_10_luid_0x0_0xA_phys_0", 4e9),
                ("pid_11_luid_0x0_0xA_phys_0", 1e9),
                ("pid_10_luid_0x0_0xB_phys_0", 1e6),
                ("pid_99_luid_0x0_0xB_phys_0", 8e9),
            ]),
        };
        let mut sample = Sample::default();
        counters.apply(&[10, 11], &mut sample);
        assert_eq!(sample.gpu_percent, Some(90.5));
        assert_eq!(sample.gpu_memory_used, Some(6_000_000_000));
        assert_eq!(sample.games, BTreeMap::from([(10, 4_000_000_000), (11, 1_000_000_000)]));

        let mut nothing = Sample::default();
        counters.apply(&[12], &mut nothing);
        assert_eq!(nothing, Sample::default());
    }
}
