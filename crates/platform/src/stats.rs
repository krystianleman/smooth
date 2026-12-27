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

#[derive(Default)]
pub struct Sampler {
    /// Odczyty z ostatnich 5 s, od najstarszego.
    readings: VecDeque<Reading>,
    /// Dyski z numerem napędu; odświeżane rzadziej niż liczniki.
    disks: Option<(Instant, Vec<(Disk, Option<u32>)>)>,
    gpus: Gpus,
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
        let gpus = if gpu { self.gpus.sample() } else { vec![] };
        // Po odczytach dysków, bo czas musi pasować do ich liczników.
        let now = Instant::now();
        self.add(Reading { at: now, cpu: cpu_times(), net: traffic(), mem: m.ullTotalPhys - m.ullAvailPhys, drives });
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

struct Card {
    luid: LUID,
    name: String,
    engines: u32,
}
/// Silnik karty (3D, kopiowanie, wideo…) i jego ostatnie odczyty: kiedy i ile dotąd pracował, w 100 ns.
struct Engine {
    luid: LUID,
    node: u32,
    seen: VecDeque<(Instant, i64)>,
}
impl Engine {
    fn add(&mut self, at: Instant, time: i64) {
        self.seen.push_back((at, time));
        // Jak w `Sampler::add`: najstarszy odczyt obejmuje całe okno.
        while self.seen.get(1).is_some_and(|x| at - x.0 >= WINDOW) {
            self.seen.pop_front();
        }
    }
    fn busy(&self) -> f32 {
        let (Some(a), Some(b)) = (self.seen.front(), self.seen.back()) else { return 0.0 };
        let time = (b.0 - a.0).as_nanos() as f64 / 100.0;
        if time > 0.0 {
            ((b.1 - a.1) as f64 / time).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
    /// Pracował choć raz od włączenia komputera.
    fn used(&self) -> bool {
        self.seen.back().is_some_and(|x| x.1 > 0)
    }
}

/// Od takiej zajętości najbardziej obciążony silnik jest czytany za każdym razem.
const AT_WORK: f32 = 0.005;
/// Od takiej pozostałe mają mniejsze znaczenie, a zajęta karta odpowiada dwa razy wolniej.
const LOADED: f32 = 0.05;
/// Najwięcej pytań o silniki w jednym odczycie.
const ASKS: usize = 2;
/// Nie częściej szuka się kart, gdy któraś przestała odpowiadać.
const SEARCH: Duration = Duration::from_secs(10);

/// Zajętość kart. Jedno pytanie o silnik trwa ok. 0,4 ms, a silników bywa ponad 20 i prawie wszystkie stoją.
/// Dlatego za każdym razem czytany jest tylko najbardziej obciążony, bo to jego widać na pasku, a pozostałe
/// po kolei. Licznik silnika rośnie sam, więc rzadszy odczyt niczego nie gubi, a najwyżej później zauważa zmianę.
#[derive(Default)]
struct Gpus {
    cards: Vec<Card>,
    engines: Vec<Engine>,
    searched: Option<Instant>,
    read: Option<Instant>,
    /// Który to odczyt.
    turn: usize,
}
impl Gpus {
    fn sample(&mut self) -> Vec<Gpu> {
        let now = Instant::now();
        let fresh = self.read.is_none_or(|t| now - t > BREAK);
        let lost = self.engines.is_empty() && self.searched.is_none_or(|t| now - t >= SEARCH);
        self.read = Some(now);
        if fresh || lost {
            self.search(now);
        } else {
            for i in self.due() {
                let e = &mut self.engines[i];
                match engine_time(e.luid, e.node) {
                    Some(t) => e.add(Instant::now(), t),
                    // Po aktualizacji sterownika karta ma nowy numer, a stary przestaje odpowiadać.
                    None => {
                        self.engines.clear();
                        break;
                    }
                }
            }
        }
        self.busy()
    }
    /// Wszystkie karty i pierwszy odczyt każdego silnika, który odpowiada.
    fn search(&mut self, now: Instant) {
        self.searched = Some(now);
        self.cards = cards();
        self.engines.clear();
        for c in &self.cards {
            self.engines.extend((0..c.engines).filter_map(|node| {
                let t = engine_time(c.luid, node)?;
                Some(Engine { luid: c.luid, node, seen: VecDeque::from([(Instant::now(), t)]) })
            }));
        }
    }
    /// Które silniki przeczytać teraz.
    fn due(&mut self) -> Vec<usize> {
        self.turn += 1;
        let busy: Vec<f32> = self.engines.iter().map(Engine::busy).collect();
        let top = (0..busy.len()).max_by(|a, b| busy[*a].total_cmp(&busy[*b])).filter(|i| busy[*i] >= AT_WORK);
        let (mut used, mut unused) = (0..busy.len()).filter(|i| Some(*i) != top).partition::<Vec<_>, _>(|i| self.engines[*i].used());
        // Najpierw te, które czekają najdłużej.
        for list in [&mut used, &mut unused] {
            list.sort_by_key(|i| self.engines[*i].seen.back().map(|x| x.0));
        }
        let loaded = top.is_some_and(|i| busy[i] >= LOADED);
        let mut v: Vec<usize> = top.into_iter().collect();
        if loaded && self.turn % 2 == 0 {
            return v;
        }
        // Silnik, który jeszcze nigdy nie pracował, ma kolej co czwarty raz.
        let rare = if loaded { self.turn % 8 == 1 } else { self.turn % 4 == 1 };
        let rare = unused.into_iter().take(if used.is_empty() { ASKS } else { rare as usize });
        v.extend(rare.chain(used).take(ASKS - v.len()));
        v
    }
    /// Karta jest tak zajęta, jak najbardziej obciążony z jej silników.
    fn busy(&self) -> Vec<Gpu> {
        let most = |c: &Card| self.engines.iter().filter(|e| e.luid == c.luid).map(Engine::busy).fold(0.0, f32::max);
        self.cards.iter().map(|c| Gpu { name: c.name.clone(), busy: most(c) }).collect()
    }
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
        Reading { at, cpu, net, mem, drives: HashMap::new() }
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
    fn gpus(engines: &[(i32, i64)], at: Instant) -> Gpus {
        let luid = |n| LUID { LowPart: 0, HighPart: n };
        Gpus {
            cards: [1, 2].map(|n| Card { luid: luid(n), name: n.to_string(), engines: 0 }).into(),
            engines: engines.iter().enumerate().map(|(i, e)| Engine { luid: luid(e.0), node: i as u32, seen: VecDeque::from([(at, e.1)]) }).collect(),
            ..Default::default()
        }
    }
    #[test]
    fn a_card_is_as_busy_as_its_busiest_engine() {
        let t0 = Instant::now();
        let mut g = gpus(&[(1, 0), (1, 0), (2, 77)], t0);
        for i in 1..=4i64 {
            // Pół sekundy to 5 mln jednostek: silnik 0 pracuje 20%, silnik 1 60%, druga karta stoi.
            for (n, t) in [(0, i * 1_000_000), (1, i * 3_000_000), (2, 77)] {
                g.engines[n].add(t0 + Duration::from_millis(500 * i as u64), t);
            }
        }
        assert_eq!(g.busy().iter().map(|g| g.busy).collect::<Vec<_>>(), [0.6, 0.0]);
    }
    /// Ile razy w 24 odczytach (12 s) czytano każdy silnik, gdy pierwszy pracuje z taką zajętością.
    fn reads(load: f64) -> Vec<u32> {
        let t0 = Instant::now();
        // Silniki 1–4 kiedyś pracowały, 5–7 nigdy.
        let mut g = gpus(&[(1, 5), (1, 5), (1, 5), (2, 5), (2, 5), (1, 0), (2, 0), (2, 0)], t0);
        g.engines[0].add(t0 + Duration::from_millis(1), 5 + (load * 10_000.0) as i64);
        let mut reads = vec![0; 8];
        for i in 1..=24u64 {
            let due = g.due();
            assert!(due.len() <= ASKS);
            for n in due {
                reads[n] += 1;
                let at = t0 + Duration::from_millis(500 * i);
                let e = &mut g.engines[n];
                let (was, time) = *e.seen.back().unwrap();
                let work = if n == 0 { ((at - was).as_nanos() as f64 / 100.0 * load) as i64 } else { 0 };
                e.add(at, time + work);
            }
        }
        reads
    }
    #[test]
    fn the_busiest_engine_is_read_every_time_and_the_others_in_turn() {
        for load in [0.02, 1.0] {
            let r = reads(load);
            assert_eq!(r[0], 24, "{load}: {r:?}");
            assert!(r[1..].iter().all(|n| *n > 0), "{load}: {r:?}");
        }
        let (idle, loaded) = (reads(0.0), reads(1.0));
        assert_eq!((idle.iter().sum::<u32>(), loaded.iter().sum::<u32>()), (48, 36));
        assert!(idle.iter().all(|n| *n > 0), "{idle:?}");
    }
    #[test]
    fn work_noticed_late_still_counts_in_full() {
        let (t0, mut g) = (Instant::now(), gpus(&[(1, 5)], Instant::now()));
        let e = &mut g.engines[0];
        // Stał 4 s, potem 2 s pracował, a przeczytano go dopiero teraz.
        e.seen = VecDeque::from([(t0, 5)]);
        e.add(t0 + Duration::from_secs(4), 5);
        e.add(t0 + Duration::from_secs(6), 20_000_005);
        assert!((e.busy() - 2.0 / 6.0).abs() < 1e-6);
        // Po całym oknie pracy średnia jest pełna.
        for i in 1..=6i64 {
            e.add(t0 + Duration::from_millis(6000 + 500 * i as u64), 20_000_005 + 5_000_000 * i);
        }
        assert_eq!(e.busy(), 1.0);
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
