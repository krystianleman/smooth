//! Processor, memory, disks, network traffic. Read only while something shows them.
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dxgi::*;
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
/// Karta graficzna.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Gpu {
    pub name: String,
    /// Zajętość najbardziej obciążonego silnika (3D, wideo…), jak w Menedżerze zadań, 0–1.
    pub busy: f32,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Stats {
    /// 0–1.
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disks: Vec<Disk>,
    pub gpus: Vec<Gpu>,
    /// Bytes per second.
    pub down: f64,
    pub up: f64,
}
impl Stats {
    /// Dysk najbardziej zajęty pracą. Porównuje pełne procenty, a przy remisie bierze pierwszy, żeby litera nie skakała w spoczynku.
    pub fn busiest(&self) -> Option<&Disk> {
        self.disks.iter().rev().max_by_key(|d| (d.busy * 100.0).round() as u32)
    }
    /// Najbardziej obciążona karta graficzna.
    pub fn busiest_gpu(&self) -> Option<&Gpu> {
        self.gpus.iter().rev().max_by_key(|g| (g.busy * 100.0).round() as u32)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub exe: String,
    pub cpu: f32,
    pub memory: u64,
}

/// Z tylu sekund liczona jest średnia krocząca.
const WINDOW: Duration = Duration::from_secs(5);
/// Po takiej przerwie (pasek był schowany) średnia zaczyna się od nowa.
const BREAK: Duration = Duration::from_secs(3);
/// Jak długo ważna jest lista dysków z wolnym miejscem.
const DISKS: Duration = Duration::from_secs(2);

/// Jeden odczyt liczników, które tylko rosną.
#[derive(Clone, Debug)]
struct Reading {
    at: Instant,
    /// Idle and total.
    cpu: (u64, u64),
    /// Numer karty sieciowej, odebrane, wysłane.
    net: Option<(u32, u64, u64)>,
    mem: u64,
    /// Idle time and clock of each drive, by its number.
    drives: HashMap<u32, (i64, i64)>,
    /// Czas pracy silników kart w 100 ns, według karty i numeru silnika.
    engines: HashMap<(i64, u32), i64>,
}

/// Średnie z okna.
#[derive(Debug, PartialEq, Default)]
struct Means {
    cpu: f32,
    mem: u64,
    down: f64,
    up: f64,
}
fn means(r: &VecDeque<Reading>) -> Means {
    let (Some(a), Some(b)) = (r.front(), r.back()) else { return Means::default() };
    let (idle, total) = (b.cpu.0.saturating_sub(a.cpu.0), b.cpu.1.saturating_sub(a.cpu.1));
    // Po zmianie karty sieciowej jej licznik nie ma związku z poprzednim, więc liczą się tylko pary z tej samej.
    let (mut rx, mut tx) = (0, 0);
    for (x, y) in r.iter().zip(r.iter().skip(1)) {
        if let (Some(x), Some(y)) = (x.net, y.net) {
            if x.0 == y.0 {
                rx += y.1.saturating_sub(x.1);
                tx += y.2.saturating_sub(x.2);
            }
        }
    }
    let s = (b.at - a.at).as_secs_f64().max(0.001);
    Means {
        cpu: if total == 0 { 0.0 } else { (1.0 - idle as f64 / total as f64).clamp(0.0, 1.0) as f32 },
        mem: r.iter().map(|x| x.mem).sum::<u64>() / r.len() as u64,
        down: rx as f64 / s,
        up: tx as f64 / s,
    }
}
/// Średnia zajętość napędu, od pierwszego odczytu, w którym jest.
fn drive_busy(r: &VecDeque<Reading>, n: u32) -> f32 {
    let mut seen = r.iter().filter_map(|x| x.drives.get(&n).copied());
    seen.next().zip(seen.next_back()).map_or(0.0, |(a, b)| busy(a, b))
}

/// Średnia zajętość karty: najbardziej obciążony z jej silników.
fn gpu_busy(r: &VecDeque<Reading>, card: i64) -> f32 {
    let Some(last) = r.back() else { return 0.0 };
    let mut most = 0.0f32;
    for (engine, now) in last.engines.iter().filter(|e| e.0 .0 == card) {
        let Some((at, was)) = r.iter().find_map(|x| Some((x.at, x.engines.get(engine)?))) else { continue };
        let time = (last.at - at).as_nanos() as f64 / 100.0;
        if time > 0.0 {
            most = most.max(((now - was) as f64 / time).clamp(0.0, 1.0) as f32);
        }
    }
    most
}

#[derive(Default)]
pub struct Sampler {
    /// Odczyty z ostatnich 5 s, od najstarszego.
    readings: VecDeque<Reading>,
    /// Dyski z numerem napędu; odświeżane rzadziej niż liczniki.
    disks: Option<(Instant, Vec<(Disk, Option<u32>)>)>,
    cards: Vec<Card>,
    /// `(creation_time, kernel + user)` per PID for `top()`.
    per_process: HashMap<u32, (u64, u64)>,
    process_total: u64,
    top_at: Option<Instant>,
}

fn ft(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}
fn cpu_times() -> (u64, u64) {
    let (mut i, mut k, mut u) = Default::default();
    unsafe {
        let _ = GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u));
    }
    // Kernel time includes idle time.
    (ft(i), ft(k) + ft(u))
}

impl Sampler {
    /// Średnie z ostatnich 5 s, razem z odczytem zrobionym teraz.
    pub fn sample(&mut self, disks: bool, disk_activity: bool, gpu: bool) -> Stats {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe {
            let _ = GlobalMemoryStatusEx(&mut m);
        }
        let now = Instant::now();
        if !disks {
            self.disks = None;
        } else if self.disks.as_ref().is_none_or(|d| now - d.0 >= DISKS) {
            self.disks = Some((now, self::disks().into_iter().map(|d| (drive(d.letter), d)).map(|(n, d)| (d, n)).collect()));
        }
        let list = self.disks.as_ref().map_or(&[][..], |d| &d.1);
        // Partitions of one drive share its activity, as in Task Manager.
        let mut drives = HashMap::new();
        if disk_activity {
            for n in list.iter().filter_map(|d| d.1) {
                if !drives.contains_key(&n) {
                    if let Some(t) = drive_times(n) {
                        drives.insert(n, t);
                    }
                }
            }
        }
        let list = list.to_vec();
        let mut engines = HashMap::new();
        if gpu {
            // Po aktualizacji sterownika karta ma nowy numer, a stary przestaje odpowiadać.
            if self.cards.is_empty() || self.cards.iter().any(|c| engine_time(c.luid, 0).is_none()) {
                self.cards = cards();
            }
            for c in &self.cards {
                engines.extend((0..c.engines).filter_map(|n| Some(((luid_no(c.luid), n), engine_time(c.luid, n)?))));
            }
        }
        // Po odczytach dysków i kart, bo czas musi pasować do ich liczników.
        let now = Instant::now();
        self.add(Reading { at: now, cpu: cpu_times(), net: traffic(), mem: m.ullTotalPhys - m.ullAvailPhys, drives, engines });
        let gpus = if gpu { self.cards.iter().map(|c| Gpu { name: c.name.clone(), busy: gpu_busy(&self.readings, luid_no(c.luid)) }).collect() } else { vec![] };
        let v = means(&self.readings);
        let disks = list.into_iter().map(|(d, n)| Disk { busy: n.map_or(0.0, |n| drive_busy(&self.readings, n)), ..d }).collect();
        Stats { cpu: v.cpu, mem_used: v.mem, mem_total: m.ullTotalPhys, disks, gpus, down: v.down, up: v.up }
    }

    fn add(&mut self, r: Reading) {
        if self.readings.back().is_some_and(|b| r.at - b.at > BREAK) {
            self.readings.clear();
        }
        let now = r.at;
        self.readings.push_back(r);
        // Najstarszy zostaje, dopóki następny nie obejmuje sam całego okna.
        while self.readings.get(1).is_some_and(|x| now - x.at >= WINDOW) {
            self.readings.pop_front();
        }
    }

    /// Drop cached per-process timings so reopening the widget starts fresh.
    pub fn clear_top(&mut self) {
        self.per_process.clear();
        self.process_total = 0;
        self.top_at = None;
    }

    /// The hungriest programs, processes of one program added together.
    pub fn top(&mut self, n: usize, by_memory: bool) -> Vec<Process> {
        let now = Instant::now();
        // When the widget was closed (e.g. with no stats island on the bar), old deltas are stale.
        if self.top_at.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(5)) {
            self.clear_top();
        }
        let mut by_exe: HashMap<String, (f32, u64)> = HashMap::new();
        let mut seen = HashMap::with_capacity(self.per_process.len());
        let (_, total) = cpu_times();
        let dt = total.saturating_sub(self.process_total).max(1);
        let mut buf = [0u16; 1024];
        unsafe {
            let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return vec![] };
            let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(s, &mut e).is_ok();
            while more {
                let pid = e.th32ProcessID;
                if let Some(p) = (pid > 4).then(|| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()).flatten() {
                    let mut c = PROCESS_MEMORY_COUNTERS_EX::default();
                    let _ = GetProcessMemoryInfo(p, &mut c as *mut _ as _, size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32);
                    let (mut a, mut b, mut k, mut u) = Default::default();
                    let _ = GetProcessTimes(p, &mut a, &mut b, &mut k, &mut u);
                    let mut len = buf.len() as u32;
                    let exe = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).map(|_| String::from_utf16_lossy(&buf[..len as usize])).unwrap_or_default();
                    let _ = CloseHandle(p);
                    let (created, used) = (ft(a), ft(k) + ft(u));
                    let cpu = process_cpu(self.per_process.get(&pid).copied(), created, used, dt);
                    seen.insert(pid, (created, used));
                    if !exe.is_empty() {
                        let entry = by_exe.entry(exe).or_insert((0.0, 0));
                        entry.0 += cpu;
                        entry.1 += c.PrivateUsage as u64;
                    }
                }
                more = Process32NextW(s, &mut e).is_ok();
            }
            let _ = CloseHandle(s);
        }
        self.per_process = seen;
        self.process_total = total;
        self.top_at = Some(now);
        let mut out: Vec<Process> = by_exe.into_iter().map(|(exe, (cpu, memory))| Process { exe, cpu, memory }).collect();
        if by_memory {
            out.sort_by_key(|p| std::cmp::Reverse(p.memory));
        } else {
            out.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.memory.cmp(&a.memory)));
        }
        out.truncate(n);
        out
    }
}

fn process_cpu(old: Option<(u64, u64)>, created: u64, used: u64, dt: u64) -> f32 {
    match old {
        // Ignore a reused PID so a new process does not inherit an old one's CPU delta.
        Some((old_created, old_used)) if old_created == created && dt > 0 => used.saturating_sub(old_used) as f32 / dt as f32,
        _ => 0.0,
    }
}

#[derive(Clone)]
struct Card {
    luid: LUID,
    name: String,
    engines: u32,
}
fn luid_no(l: LUID) -> i64 {
    (l.HighPart as i64) << 32 | l.LowPart as i64
}
fn ask_gpu(luid: LUID, what: D3DKMT_QUERYSTATISTICS_TYPE, node: u32) -> Option<D3DKMT_QUERYSTATISTICS_RESULT> {
    let mut q = D3DKMT_QUERYSTATISTICS { Type: what, AdapterLuid: luid, ..Default::default() };
    q.Anonymous.QueryNode.NodeId = node;
    let p = &raw mut q;
    unsafe { D3DKMTQueryStatistics(p).is_ok().then(|| (*p).QueryResult) }
}
/// Pytanie po numerze karty nie otwiera jej, więc nie budzi uśpionej.
fn engine_time(luid: LUID, node: u32) -> Option<i64> {
    ask_gpu(luid, D3DKMT_QUERYSTATISTICS_NODE, node).map(|r| unsafe { r.NodeInformation.GlobalInformation.RunningTime })
}
/// Karty graficzne poza programową.
fn cards() -> Vec<Card> {
    let mut v: Vec<Card> = vec![];
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return v };
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            i += 1;
            let Ok(d) = a.GetDesc1() else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || v.iter().any(|c| c.luid == d.AdapterLuid) {
                continue;
            }
            let Some(r) = ask_gpu(d.AdapterLuid, D3DKMT_QUERYSTATISTICS_ADAPTER, 0) else { continue };
            v.push(Card { luid: d.AdapterLuid, name: crate::util::text(&d.Description), engines: r.AdapterInformation.NodeCount.min(64) });
        }
    }
    v
}

fn traffic() -> Option<(u32, u64, u64)> {
    unsafe {
        // Only the interface that leads to the internet; virtual ones would count twice.
        let mut i = 0u32;
        if GetBestInterface(u32::from_le_bytes([1, 1, 1, 1]), &mut i) != 0 {
            return None;
        }
        let mut row = MIB_IF_ROW2 { InterfaceIndex: i, ..Default::default() };
        if GetIfEntry2(&mut row).is_err() {
            return None;
        }
        Some((i, row.InOctets, row.OutOctets))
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
    #[test]
    fn busiest_disk_is_shown_and_ties_go_to_the_first() {
        let with = |busy: &[(char, f32)]| Stats { disks: busy.iter().map(|&(letter, busy)| Disk { letter, busy, ..Default::default() }).collect(), ..Default::default() };
        let letter = |s: Stats| s.busiest().map(|d| d.letter);
        assert_eq!(letter(with(&[('C', 0.1), ('E', 0.9), ('F', 0.4)])), Some('E'));
        assert_eq!(letter(with(&[('C', 0.0), ('E', 0.0)])), Some('C'));
        assert_eq!(letter(with(&[('C', 0.011), ('E', 0.014)])), Some('C'));
        assert_eq!(letter(with(&[])), None);
    }
    #[test]
    fn process_cpu_ignores_reused_pids_and_clears_state() {
        assert_eq!(process_cpu(None, 10, 50, 100), 0.0);
        assert_eq!(process_cpu(Some((10, 20)), 10, 45, 100), 0.25);
        assert_eq!(process_cpu(Some((10, 20)), 99, 45, 100), 0.0);
        let mut s = Sampler { process_total: 123, top_at: Some(Instant::now()), ..Default::default() };
        s.per_process.insert(42, (10, 20));
        s.clear_top();
        assert!(s.per_process.is_empty());
        assert_eq!(s.process_total, 0);
        assert!(s.top_at.is_none());
    }
    #[test]
    fn sample_skips_disks_and_clears_drive_history_when_unused() {
        let mut s = Sampler { disks: Some((Instant::now(), vec![(Disk::default(), Some(0))])), ..Default::default() };
        let out = s.sample(false, false, false);
        assert!(out.disks.is_empty() && s.disks.is_none());
        assert!(s.readings.iter().all(|r| r.drives.is_empty()));
    }
    fn reading(at: Instant, cpu: (u64, u64), net: Option<(u32, u64, u64)>, mem: u64) -> Reading {
        Reading { at, cpu, net, mem, drives: HashMap::new(), engines: HashMap::new() }
    }
    #[test]
    fn the_mean_covers_five_seconds() {
        let (t0, mut s) = (Instant::now(), Sampler::default());
        let at = |half: u64| t0 + Duration::from_millis(500 * half);
        // Przez pierwsze 10 s procesor pracuje na 100%, potem stoi. Sieć: 1000 B na odczyt.
        for i in 0..=20u64 {
            s.add(reading(at(i), (0, i * 100), Some((7, i * 1000, 0)), 10));
        }
        assert_eq!(s.readings.len(), 11);
        assert_eq!(means(&s.readings), Means { cpu: 1.0, mem: 10, down: 2000.0, up: 0.0 });
        for i in 1..=5u64 {
            s.add(reading(at(20 + i), (i * 100, 2000 + i * 100), Some((7, 20_000, 0)), 10));
        }
        assert_eq!(means(&s.readings).cpu, 0.5, "w połowie okna spadek jest w połowie drogi");
        assert_eq!(means(&s.readings).down, 1000.0);
        for i in 6..=10u64 {
            s.add(reading(at(20 + i), (i * 100, 2000 + i * 100), Some((7, 20_000, 0)), 10));
        }
        assert_eq!(means(&s.readings).cpu, 0.0);
    }
    #[test]
    fn a_break_starts_the_mean_anew() {
        let (t0, mut s) = (Instant::now(), Sampler::default());
        s.add(reading(t0, (0, 100), None, 10));
        s.add(reading(t0 + Duration::from_secs(4), (0, 900), None, 30));
        assert_eq!((s.readings.len(), means(&s.readings).mem), (1, 30));
    }
    #[test]
    fn another_network_card_is_not_a_burst() {
        let (t0, mut s) = (Instant::now(), Sampler::default());
        for (i, net) in [Some((1, 100, 0)), Some((1, 300, 0)), Some((2, 9_000_000, 0)), None, Some((2, 9_000_000, 0))].into_iter().enumerate() {
            s.add(reading(t0 + Duration::from_millis(500 * i as u64), (0, 0), net, 0));
        }
        assert_eq!(means(&s.readings).down, 100.0);
    }
    #[test]
    fn a_card_is_as_busy_as_its_busiest_engine() {
        let (t0, mut s) = (Instant::now(), Sampler::default());
        for i in 0..=4i64 {
            // Pół sekundy to 5 mln jednostek: silnik 0 pracuje 20%, silnik 1 60%, druga karta stoi.
            let engines = HashMap::from([((1, 0), i * 1_000_000), ((1, 1), i * 3_000_000), ((2, 0), 77)]);
            s.add(Reading { engines, ..reading(t0 + Duration::from_millis(500 * i as u64), (0, 0), None, 0) });
        }
        assert_eq!((gpu_busy(&s.readings, 1), gpu_busy(&s.readings, 2), gpu_busy(&s.readings, 3)), (0.6, 0.0, 0.0));
    }
    #[test]
    fn a_drive_counts_from_when_it_is_there() {
        let (t0, mut s) = (Instant::now(), Sampler::default());
        for (i, d) in [None, Some((0, 0)), Some((75, 100))].into_iter().enumerate() {
            s.add(Reading { drives: d.map(|d| (3, d)).into_iter().collect(), ..reading(t0 + Duration::from_millis(500 * i as u64), (0, 0), None, 0) });
        }
        assert_eq!(drive_busy(&s.readings, 3), 0.25);
        assert_eq!(drive_busy(&s.readings, 4), 0.0);
    }
}
