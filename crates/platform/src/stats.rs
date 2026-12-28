//! Processor, memory, disks, network traffic. Read only while something shows them.
use std::time::Instant;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Ioctl::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::IO::DeviceIoControl;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Disk {
    pub letter: char,
    pub label: String,
    pub free: u64,
    pub total: u64,
    /// How much of the time the drive it is on was at work, 0–1.
    pub busy: f32,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Stats {
    /// 0–1.
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disks: Vec<Disk>,
    /// Bytes per second.
    pub down: f64,
    pub up: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub exe: String,
    pub cpu: f32,
    pub memory: u64,
}

#[derive(Default)]
pub struct Sampler {
    cpu: (u64, u64),
    net: Option<(u64, u64, Instant)>,
    per_process: std::collections::HashMap<u32, (u64, u64)>,
    last_scan: Option<Instant>,
    last_cpu: f32,
    /// Idle time and clock of each drive, by its number.
    drives: std::collections::HashMap<u32, (i64, i64)>,
    process_total: u64,
    capacity: Option<(Instant, Vec<Disk>)>,
}

fn ft(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}
fn cpu_times() -> (u64, u64) {
    let (mut i, mut k, mut u) = Default::default();
    unsafe {
        if GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_err() { return (0, 0); }
    }
    // Kernel time includes idle time.
    (ft(i), ft(k) + ft(u))
}

fn fraction(used: u64, total: u64) -> f32 {
    if total == 0 { return 0.0; }
    (used.min(total) as f64 / total as f64) as f32
}

fn process_load(old: Option<&(u64, u64)>, born: u64, used: u64, dt: u64) -> f32 {
    match old {
        Some(&(start, previous)) if start == born => fraction(used.saturating_sub(previous), dt),
        _ => 0.0,
    }
}

impl Sampler {
    pub fn sample(&mut self) -> Stats {
        self.sample_for(true, true, true, true)
    }
    pub fn sample_for(&mut self, network: bool, disk: bool, activity: bool, detail: bool) -> Stats {
        let (idle, total) = cpu_times();
        let (di, dt) = (idle.saturating_sub(self.cpu.0), total.saturating_sub(self.cpu.1));
        if total > 0 {
            if self.cpu.1 != 0 && dt > 0 {
                self.last_cpu = fraction(dt.saturating_sub(di), dt);
            }
            self.cpu = (idle, total);
        }
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe {
            let _ = GlobalMemoryStatusEx(&mut m);
        }
        let io = network.then(traffic);
        let now = Instant::now();
        let (mut down, mut up) = (0.0, 0.0);
        if let (Some((rx, tx)), Some((r0, t0, at))) = (io, self.net) {
            let s = (now - at).as_secs_f64().max(0.001);
            (down, up) = (rx.saturating_sub(r0) as f64 / s, tx.saturating_sub(t0) as f64 / s);
        }
        self.net = io.map(|(rx, tx)| (rx, tx, now));
        let mut disks = Vec::new();
        if disk {
            if detail || self.capacity.as_ref().is_none_or(|(at, _)| at.elapsed().as_secs() >= 15) {
                self.capacity = Some((now, self::disks()));
            }
            if let Some((_, cached)) = &self.capacity {
                disks.extend(cached.iter().take(if detail { usize::MAX } else { 1 }).cloned());
            }
        } else {
            self.capacity = None;
        }
        if disk && activity { self.activity(&mut disks); } else { self.drives.clear(); }
        Stats { cpu: self.last_cpu, mem_used: m.ullTotalPhys.saturating_sub(m.ullAvailPhys), mem_total: m.ullTotalPhys, disks, down, up }
    }

    /// Partitions of one drive share its activity, as in Task Manager.
    fn activity(&mut self, disks: &mut [Disk]) {
        let mut seen = std::collections::HashMap::new();
        for d in disks {
            let Some(n) = drive(d.letter) else { continue };
            let Some(now) = seen.get(&n).copied().or_else(|| drive_times(n)) else { continue };
            seen.insert(n, now);
            d.busy = self.drives.get(&n).map_or(0.0, |was| busy(*was, now));
        }
        self.drives = seen;
    }

    /// The hungriest programs, processes of one program added together.
    pub fn top(&mut self, n: usize, by_memory: bool) -> Vec<Process> {
        let mut out: Vec<Process> = vec![];
        let mut seen = std::collections::HashMap::new();
        let (_, total) = cpu_times();
        let now = Instant::now();
        if self.last_scan.is_none_or(|t| now.duration_since(t).as_secs_f32() > 2.5) || total == 0 {
            self.per_process.clear();
        }
        let warm = !self.per_process.is_empty() && total > self.process_total;
        let dt = total.saturating_sub(self.process_total);
        unsafe {
            let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(s, &mut e).is_ok();
            while more {
                let pid = e.th32ProcessID;
                if let Some(p) = (pid > 4).then(|| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()).flatten() {
                    let mut c = PROCESS_MEMORY_COUNTERS_EX2::default();
                    let bytes = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
                    let resident = if GetProcessMemoryInfo(p, &mut c as *mut _ as _, bytes).is_ok() && c.cb >= bytes {
                        c.PrivateWorkingSetSize as u64
                    } else { 0 };
                    let (mut a, mut b, mut k, mut u) = Default::default();
                    let timed = GetProcessTimes(p, &mut a, &mut b, &mut k, &mut u).is_ok();
                    let (mut buf, mut len) = ([0u16; 1024], 1024u32);
                    let exe = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).map(|_| String::from_utf16_lossy(&buf[..len as usize])).unwrap_or_default();
                    let _ = CloseHandle(p);
                    let used = ft(k) + ft(u);
                    let cpu = process_load(self.per_process.get(&pid), ft(a), used, dt);
                    if timed && total > 0 { seen.insert(pid, (ft(a), used)); }
                    if !exe.is_empty() {
                        match out.iter_mut().find(|o| o.exe == exe) {
                            Some(o) => {
                                o.cpu = (o.cpu + cpu).min(1.0);
                                o.memory += resident;
                            }
                            None => out.push(Process { exe, cpu, memory: resident }),
                        }
                    }
                }
                more = Process32NextW(s, &mut e).is_ok();
            }
            let _ = CloseHandle(s);
        }
        self.per_process = seen;
        self.process_total = total;
        self.last_scan = Some(now);
        if !by_memory && !warm { return vec![]; }
        if by_memory {
            out.retain(|p| p.memory > 0);
            out.sort_by_key(|p| std::cmp::Reverse(p.memory));
        } else {
            out.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)));
        }
        out.truncate(n);
        out
    }
}

#[cfg(test)]
mod sample_tests {
    use super::*;
    #[test]
    fn cpu_requires_matching_process_and_interval() {
        let old = Some(&(14, 100));
        assert_eq!(process_load(old, 14, 130, 120), 0.25);
        assert_eq!(process_load(old, 15, 130, 120), 0.0);
        assert_eq!(process_load(old, 14, 130, 0), 0.0);
        assert_eq!(process_load(old, 14, 99, 120), 0.0);
        assert_eq!(process_load(old, 14, 500, 120), 1.0);
    }
    #[test]
    fn real_working_sets_and_cpu() {
        let mut s = Sampler::default();
        s.sample();
        let rows = s.top(2048, true);
        let me = std::env::current_exe().unwrap();
        assert!(rows.iter().any(|r| r.memory > 0 && r.exe.ends_with(me.file_name().unwrap().to_str().unwrap())));
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let sample = s.sample();
        assert!((0.0..=1.0).contains(&sample.cpu));
        assert!(sample.mem_used > 0 && sample.mem_used <= sample.mem_total);
        let rows = s.top(2048, false);
        assert!(!rows.is_empty() && rows.iter().all(|p| (0.0..=1.0).contains(&p.cpu)));
        for p in rows.iter().filter(|p| ["brave.exe","discord.exe","steamwebhelper.exe","chatgpt.exe","obs64.exe","obs-browser-page.exe"].contains(&p.exe.split('\\').next_back().unwrap().to_lowercase().as_str())) {
            println!("{} {:.1} MiB {:.1}% CPU", crate::util::file_stem(&p.exe), p.memory as f64 / 1048576.0, p.cpu * 100.0);
        }
        s.last_scan = Some(Instant::now() - std::time::Duration::from_secs(5));
        assert!(s.top(6, false).is_empty());
    }
}

fn traffic() -> (u64, u64) {
    unsafe {
        // Only the interface that leads to the internet; virtual ones would count twice.
        let mut i = 0u32;
        if GetBestInterface(u32::from_le_bytes([1, 1, 1, 1]), &mut i) != 0 {
            return (0, 0);
        }
        let mut row = MIB_IF_ROW2 { InterfaceIndex: i, ..Default::default() };
        if GetIfEntry2(&mut row).is_err() {
            return (0, 0);
        }
        (row.InOctets, row.OutOctets)
    }
}

/// The part of the time between two readings of (idle time, clock) that was not idle.
fn busy(was: (i64, i64), now: (i64, i64)) -> f32 {
    let (idle, time) = (now.0 - was.0, now.1 - was.1);
    if time <= 0 {
        return 0.0;
    }
    (1.0 - idle as f64 / time as f64).clamp(0.0, 1.0) as f32
}
/// Ask a drive something that needs no rights and does not wake it up.
fn ask<T: Default>(path: &str, code: u32) -> Option<T> {
    unsafe {
        let h = CreateFileW(&HSTRING::from(path), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, Default::default(), None).ok()?;
        let (mut out, mut n) = (T::default(), 0u32);
        let done = DeviceIoControl(h, code, None, 0, Some(&mut out as *mut T as _), size_of::<T>() as u32, Some(&mut n), None);
        let _ = CloseHandle(h);
        done.ok().map(|_| out)
    }
}
/// The number of the drive a letter is on. A volume over several drives has none.
fn drive(letter: char) -> Option<u32> {
    ask::<STORAGE_DEVICE_NUMBER>(&format!(r"\\.\{letter}:"), IOCTL_STORAGE_GET_DEVICE_NUMBER).map(|d| d.DeviceNumber)
}
fn drive_times(n: u32) -> Option<(i64, i64)> {
    ask::<DISK_PERFORMANCE>(&format!(r"\\.\PhysicalDrive{n}"), IOCTL_DISK_PERFORMANCE).map(|p| (p.IdleTime, p.QueryTime))
}

/// The letters of the disks that are built in, or behave like it.
pub(crate) fn fixed() -> Vec<char> {
    const FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let letters = (0..26u32).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i as u8) as char);
    letters.filter(|l| unsafe { GetDriveTypeW(&HSTRING::from(format!("{l}:\\"))) == FIXED }).collect()
}
pub fn disks() -> Vec<Disk> {
    fixed()
        .into_iter()
        .filter_map(|letter| unsafe {
            let root = HSTRING::from(format!("{letter}:\\"));
            let (mut free, mut total) = (0u64, 0u64);
            GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None).ok()?;
            let mut b = [0u16; 64];
            let _ = GetVolumeInformationW(&root, Some(&mut b), None, None, None, None);
            (total > 0).then(|| Disk { letter, label: crate::util::text(&b), free, total, busy: 0.0 })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activity_is_the_time_not_idle() {
        assert_eq!(busy((0, 0), (75, 100)), 0.25);
        assert_eq!(busy((50, 100), (50, 200)), 1.0);
        // The two clocks are not read at the very same moment.
        assert_eq!(busy((0, 0), (101, 100)), 0.0);
        assert_eq!(busy((10, 100), (10, 100)), 0.0);
        // After a drive was taken out and another has its number.
        assert_eq!(busy((500, 900), (1, 2)), 0.0);
    }
}

#[test]
fn idle_widgets_skip_io() {
    let mut s = Sampler::default();
    let v = s.sample_for(false, false, false, false);
    assert!(s.net.is_none() && s.capacity.is_none() && s.drives.is_empty() && v.disks.is_empty());
    assert!(v.mem_total > 0);
    s.sample_for(false, true, false, false);
    let at = s.capacity.as_ref().unwrap().0;
    s.sample_for(false, true, false, false);
    assert_eq!(at, s.capacity.as_ref().unwrap().0);
    assert!(s.drives.is_empty());
}
#[test]
#[ignore = "manual local sampling benchmark"]
fn sample_cost() {
    for mode in ["full", "capacity", "cpu_memory"] {
        let mut s = Sampler::default();
        let start = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(s.sample_for(mode == "full", mode != "cpu_memory", mode == "full", mode == "full"));
        }
        println!("{mode}: {:?} per sample", start.elapsed() / 100);
    }
}
