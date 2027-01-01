//! Where the lyric writer runs on this computer: whole on a graphics card,
//! partly on it, or on the processor.
//!
//! Vulkan calls every card empty on Windows, also one that is full of
//! something else, and a full card is slower than the processor: Windows
//! then moves memory to and fro (11 to 46 s for a lyric, against 17). So
//! what is taken comes from Windows' own counters, for every maker's card.
//!
//! Measured with the 4-bit Gemma model, a lyric of eight lines: whole on
//! the card 5 s, 36 layers of 42 on it 8 s, 20 layers 10 s, processor 17 s.
//! Graphics built into a processor (Intel, 2024) took as long as the
//! processor itself and 2 GB more memory: it is not used.

use crate::lyric_model::Model;

const MIB: u64 = 1 << 20;
/// Left free on a card: what the desktop and the driver take besides.
const SPARE: u64 = 300;
/// With fewer layers a card gains nothing worth its start.
const FEWEST: u32 = 20;
/// Less memory of its own than this and it is built into a processor, or
/// too small for [`FEWEST`] layers of any model used here.
const OWN: u64 = 2300;

/// A graphics adapter as Windows describes it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Card {
    pub name: String,
    /// Memory of its own, in bytes.
    pub own: u64,
    /// What all programs have taken of it, in bytes. `None`: Windows does
    /// not say.
    pub taken: Option<u64>,
}

/// A device in the list of the program that runs the model: what it is
/// called there (`Vulkan1`), its name and its memory in MiB.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Device { pub id: String, pub name: String, pub mib: u64 }

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Facts {
    pub cards: Vec<Card>,
    pub devices: Vec<Device>,
    /// Memory that is free now, in bytes.
    pub memory: u64,
    /// Cores of the processor (not threads).
    pub cores: usize,
    /// It has the instructions (AVX2) of processors since about 2014.
    pub modern: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Way {
    /// `layers` of the model on `device`; all of them: [`ALL`].
    Card { device: String, layers: u32 },
    /// `copy`: with a second copy of the weights in memory, which is faster.
    /// `modern`: [`Facts::modern`].
    Processor { copy: bool, modern: bool },
}
pub(crate) const ALL: u32 = 99;

/// How many layers fit on a card with `free` MiB.
fn layers(model: &Model, free: u64) -> u32 {
    let free = free.saturating_sub(SPARE);
    if free >= model.card_whole { return ALL; }
    let part = free.saturating_sub(model.card_least) * u64::from(model.layers) / (model.card_whole - model.card_least);
    if part as u32 >= FEWEST { part as u32 } else { 0 }
}

/// Names of one card from two sources: only letters and digits count.
fn plain(name: &str) -> String {
    let name = name.to_lowercase().replace("(tm)", "").replace("(r)", "").replace("(c)", "");
    name.chars().filter(|c| c.is_alphanumeric()).collect()
}

/// The device of the list that is `card`: by its name, or else the only one
/// with that much memory. Two cards of one name go by their memory, and by
/// their order when that is the same.
fn device_of<'a>(card: usize, facts: &'a Facts) -> Option<&'a Device> {
    let wanted = &facts.cards[card];
    let name = plain(&wanted.name);
    let near = |d: &&Device| d.mib.abs_diff(wanted.own / MIB) * 12 < wanted.own / MIB;
    let named = || facts.devices.iter().filter(|d| plain(&d.name) == name);
    let alike = |c: &&Card| plain(&c.name) == name && c.own.abs_diff(wanted.own) * 12 < wanted.own;
    let twins = facts.cards[..card].iter().filter(alike).count();
    let before = facts.cards[..card].iter().filter(|c| plain(&c.name) == name).count();
    if let Some(device) = named().filter(near).nth(twins).or_else(|| named().nth(before)) { return Some(device); }
    let mut same = facts.devices.iter().filter(near)
        .filter(|d| facts.cards.iter().all(|c| plain(&c.name) != plain(&d.name)));
    same.next().filter(|_| same.next().is_none())
}

pub(crate) fn processor(facts: &Facts, model: &Model) -> Way {
    Way::Processor { copy: facts.memory >= model.memory * MIB, modern: facts.modern }
}

/// Four are as fast as eight here (12 s against 10 to 15), and leave the
/// computer to its user.
pub(crate) fn threads(facts: &Facts) -> usize { facts.cores.clamp(1, 4) }

/// The way for `facts`. Nothing else is looked at: the tests make up
/// computers.
pub(crate) fn choose(facts: &Facts, model: &Model) -> Way {
    let mut best: Option<(u32, u64, &Device)> = None;
    if model.layers > 0 {
        for (i, card) in facts.cards.iter().enumerate().filter(|(_, c)| c.own >= OWN * MIB) {
            let Some(device) = device_of(i, facts) else { continue };
            // Of two cards with one name nobody can be sure which is which:
            // the one with less room counts for both. A card that does not
            // say what is taken counts as a third full; the time limit does
            // the rest.
            let free = facts.cards.iter().filter(|c| plain(&c.name) == plain(&card.name))
                .map(|c| c.own.saturating_sub(c.taken.unwrap_or(c.own / 3))).min().unwrap_or(0) / MIB;
            let fit = layers(model, free);
            if fit > 0 && best.is_none_or(|(l, f, _)| (fit, free) > (l, f)) { best = Some((fit, free, device)); }
        }
    }
    match best {
        Some((layers, _, device)) => Way::Card { device: device.id.clone(), layers },
        None => processor(facts, model),
    }
}

/// Whether the list of devices is worth asking for (it takes 0.3 s, and
/// loads the graphics driver): only with a card that has memory of its own.
pub(crate) fn may_have_card(cards: &[Card]) -> bool { cards.iter().any(|c| c.own >= OWN * MIB) }

/// `  Vulkan1: NVIDIA GeForce RTX 5070 Laptop GPU (7891 MiB, 7123 MiB free)`
pub(crate) fn read_devices(text: &str) -> Vec<Device> {
    text.lines().filter_map(|line| {
        let (id, rest) = line.trim().split_once(": ")?;
        if !id.starts_with("Vulkan") || !id[6..].bytes().all(|b| b.is_ascii_digit()) || id.len() == 6 { return None; }
        let (name, memory) = rest.rsplit_once(" (")?;
        let mib = memory.split_once(" MiB")?.0.parse().ok()?;
        Some(Device { id: id.into(), name: name.trim().into(), mib })
    }).collect()
}

/// The cards of this computer and what is taken of each; nothing on other
/// systems and when Windows does not answer.
#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) fn cards() -> Vec<Card> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let taken = taken();
    let mut cards = Vec::new();
    // SAFETY: plain queries of the objects DXGI itself hands out.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return cards };
        for i in 0.. {
            let Ok(desc) = factory.EnumAdapters1(i).and_then(|adapter| adapter.GetDesc1()) else { break };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { continue; }
            let end = desc.Description.iter().position(|c| *c == 0).unwrap_or(desc.Description.len());
            let luid = format!("luid_0x{:08x}_0x{:08x}_", desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
            cards.push(Card {
                name: String::from_utf16_lossy(&desc.Description[..end]).trim().to_string(),
                own: desc.DedicatedVideoMemory as u64,
                taken: taken.as_ref().map(|all| all.iter().filter(|(name, _)| name.starts_with(&luid)).map(|(_, bytes)| bytes).sum()),
            });
        }
    }
    cards
}

/// `GPU Adapter Memory(*)\Total Committed`: what all programs have asked of
/// each adapter, also where Windows has moved it out for a moment. By its
/// English name, which works in every language of Windows.
#[cfg(all(windows, target_pointer_width = "64"))]
fn taken() -> Option<Vec<(String, u64)>> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Performance::*;
    struct Query(isize);
    impl Drop for Query {
        // SAFETY: closes the query that was opened, once.
        fn drop(&mut self) { unsafe { PdhCloseQuery(self.0); } }
    }
    // SAFETY: the buffer is as large as the function asked for, aligned for
    // the structure at its start, and outlives the names inside it.
    unsafe {
        let (mut handle, mut counter) = (0isize, 0isize);
        if PdhOpenQueryW(PCWSTR::null(), 0, &mut handle) != 0 { return None; }
        let query = Query(handle);
        if PdhAddEnglishCounterW(query.0, w!("\\GPU Adapter Memory(*)\\Total Committed"), 0, &mut counter) != 0
            || PdhCollectQueryData(query.0) != 0 { return None; }
        let (mut bytes, mut count) = (0u32, 0u32);
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut bytes, &mut count, None);
        if bytes == 0 || bytes > 1 << 20 { return None; }
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let first = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_LARGE, &mut bytes, &mut count, Some(first)) != 0 { return None; }
        let items = std::slice::from_raw_parts(first, count as usize);
        Some(items.iter().filter_map(|item| {
            Some((item.szName.to_string().ok()?.to_lowercase(), item.FmtValue.Anonymous.largeValue.max(0) as u64))
        }).collect())
    }
}

/// Free memory in bytes: of the computer, or what Windows still gives out if
/// that is less (programs may have asked for more than they use).
#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) fn memory() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: a structure of the size it says.
    unsafe { GlobalMemoryStatusEx(&mut status) }.map_or(0, |_| status.ullAvailPhys.min(status.ullAvailPageFile))
}

/// Cores of the processor: two threads of one core count once.
#[cfg(all(windows, target_pointer_width = "64"))]
fn cores() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};
    let mut bytes = 0u32;
    // SAFETY: first asks for the size, then fills a buffer of that size;
    // each entry says its own length.
    unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut bytes);
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
        let start = buffer.as_mut_ptr().cast::<u8>();
        GetLogicalProcessorInformationEx(RelationProcessorCore, Some(start.cast()), &mut bytes).ok()?;
        let (mut at, mut count) = (0usize, 0);
        while at + 8 <= bytes as usize {
            let size = (*start.add(at).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()).Size as usize;
            if size == 0 { break; }
            at += size;
            count += 1;
        }
        (count > 0).then_some(count)
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
pub(crate) fn cards() -> Vec<Card> { Vec::new() }
#[cfg(not(all(windows, target_pointer_width = "64")))]
pub(crate) fn memory() -> u64 { 0 }
#[cfg(not(all(windows, target_pointer_width = "64")))]
fn cores() -> Option<usize> { None }

/// Everything [`choose`] needs. Without `graphics` no card is looked for.
/// `devices` asks the program that runs the model for its list; not called
/// without a card worth it.
pub(crate) fn facts(graphics: bool, devices: impl FnOnce() -> Vec<Device>) -> Facts {
    let cards = if graphics { cards() } else { Vec::new() };
    let devices = if may_have_card(&cards) { devices() } else { Vec::new() };
    #[cfg(target_arch = "x86_64")]
    let modern = std::arch::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let modern = true;
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
    Facts { cards, devices, memory: memory(), cores: cores().unwrap_or(threads.div_ceil(2)), modern }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyric_model::{EARLIER, MODEL};

    const GIB: f64 = (1u64 << 30) as f64;
    fn card(name: &str, own: f64, taken: impl Into<Option<f64>>) -> Card {
        Card { name: name.into(), own: (own * GIB) as u64, taken: taken.into().map(|t: f64| (t * GIB) as u64) }
    }
    /// A computer: its cards, what the runtime lists (`name`, MiB), memory.
    fn computer(cards: Vec<Card>, listed: &[(&str, u64)], memory: f64) -> Facts {
        let devices = listed.iter().enumerate().map(|(i, (name, mib))| Device { id: format!("Vulkan{i}"), name: name.to_string(), mib: *mib }).collect();
        Facts { cards, devices, memory: (memory * GIB) as u64, cores: 8, modern: true }
    }
    fn on(device: &str, layers: u32) -> Way { Way::Card { device: device.into(), layers } }
    const FAST: Way = Way::Processor { copy: true, modern: true };
    const LEAN: Way = Way::Processor { copy: false, modern: true };

    #[test]
    fn a_card_with_room_takes_the_whole_model() {
        for (name, listed, own) in [
            ("NVIDIA GeForce RTX 5070 Laptop GPU", "NVIDIA GeForce RTX 5070 Laptop GPU", 7.7),
            ("AMD Radeon RX 7800 XT", "AMD Radeon RX 7800 XT", 15.9),
            // The two sources write trade marks differently.
            ("Intel(R) Arc(TM) A770 Graphics", "Intel(R) Arc A770 Graphics", 15.9),
        ] {
            let facts = computer(vec![card(name, own, 0.5)], &[(listed, (own * 1024.0) as u64)], 12.0);
            assert_eq!(choose(&facts, &MODEL), on("Vulkan0", ALL), "{name}");
            // The small model of earlier packages always on the processor.
            assert_eq!(choose(&facts, &EARLIER), FAST);
        }
    }

    /// Built-in graphics first in one list, last in the other: the card is
    /// found by its name.
    #[test]
    fn of_two_the_one_with_memory_of_its_own_is_taken() {
        let intel = card("Intel(R) Graphics", 0.125, 0.4);
        let big = card("NVIDIA GeForce RTX 4060 Laptop GPU", 7.8, 0.0);
        let listed = [("Intel(R) Graphics", 18347), ("NVIDIA GeForce RTX 4060 Laptop GPU", 7950)];
        assert_eq!(choose(&computer(vec![big.clone(), intel.clone()], &listed, 9.0), &MODEL), on("Vulkan1", ALL));
        let turned = [listed[1], listed[0]];
        assert_eq!(choose(&computer(vec![intel.clone(), big], &turned, 9.0), &MODEL), on("Vulkan0", ALL));
        // Two real cards: the one with more room, whichever is first.
        let pair = |a, b| computer(vec![card("NVIDIA GeForce RTX 3060", 12.0, a), card("AMD Radeon RX 6600", 8.0, b)], &[("AMD Radeon RX 6600", 8176), ("NVIDIA GeForce RTX 3060", 12288)], 9.0);
        assert_eq!(choose(&pair(0.5, 0.5), &MODEL), on("Vulkan1", ALL));
        assert_eq!(choose(&pair(11.0, 0.5), &MODEL), on("Vulkan0", ALL));
        // Two of one name: which is which nobody knows, so the fuller counts.
        let twins = |a, b| computer(vec![card("NVIDIA GeForce RTX 3060", 12.0, a), card("NVIDIA GeForce RTX 3060", 12.0, b)], &[("NVIDIA GeForce RTX 3060", 12288); 2], 9.0);
        assert!(matches!(choose(&twins(1.0, 0.0), &MODEL), Way::Card { layers: ALL, .. }));
        assert_eq!(choose(&twins(0.0, 11.5), &MODEL), FAST);
        // One name, but not one size: 8 GB empty, 4 GB nearly full.
        let named = "NVIDIA GeForce RTX 3050";
        let unlike = |taken| computer(vec![card(named, 8.0, 0.0), card(named, 4.0, taken)], &[(named, 4096), (named, 8192)], 9.0);
        assert_eq!(choose(&unlike(3.0), &MODEL), FAST);
        assert_eq!(choose(&unlike(0.2), &MODEL), on("Vulkan1", ALL));
    }

    #[test]
    fn a_full_card_is_left_alone() {
        let facts = |taken| computer(vec![card("NVIDIA GeForce RTX 5070 Laptop GPU", 7.7, taken)], &[("NVIDIA GeForce RTX 5070 Laptop GPU", 7891)], 12.0);
        assert_eq!(choose(&facts(4.5), &MODEL), on("Vulkan0", ALL));
        let Way::Card { layers, .. } = choose(&facts(5.2), &MODEL) else { panic!() };
        assert!((FEWEST..42).contains(&layers), "{layers}");
        for taken in [5.9, 7.1, 7.7, 12.0] { assert_eq!(choose(&facts(taken), &MODEL), FAST, "{taken}"); }
    }

    #[test]
    fn a_small_card_takes_a_part() {
        let facts = |own: f64, taken| computer(vec![card("NVIDIA GeForce GTX 1650", own, taken)], &[("NVIDIA GeForce GTX 1650", (own * 1024.0) as u64)], 5.0);
        assert_eq!(choose(&facts(4.0, 0.3), &MODEL), on("Vulkan0", ALL));
        // Layers as measured: 28 took 2.0 GB, 36 took 2.5.
        assert_eq!(choose(&facts(4.0, 1.6), &MODEL), on("Vulkan0", 28));
        assert_eq!(choose(&facts(4.0, 1.1), &MODEL), on("Vulkan0", 37));
        // Too few layers to be worth it; and a card of 2 GB.
        assert_eq!(choose(&facts(4.0, 2.2), &MODEL), LEAN);
        assert_eq!(choose(&facts(2.0, 0.0), &MODEL), LEAN);
    }

    #[test]
    fn built_in_graphics_and_no_driver_leave_the_processor() {
        // Built in only: the list of devices is not even asked for.
        let intel = computer(vec![card("Intel(R) UHD Graphics", 0.125, 0.3)], &[("Intel(R) UHD Graphics", 8000)], 12.0);
        assert!(!may_have_card(&intel.cards));
        assert_eq!(choose(&intel, &MODEL), FAST);
        // A card, but no Vulkan driver or no library: an empty list.
        let bare = computer(vec![card("NVIDIA GeForce RTX 3060", 12.0, 0.0)], &[], 12.0);
        assert_eq!(choose(&bare, &MODEL), FAST);
        // The list names only the built-in one: not mistaken for the card.
        let half = computer(vec![card("NVIDIA GeForce RTX 3060", 12.0, 0.0), card("Intel(R) UHD Graphics", 0.125, 0.0)], &[("Intel(R) UHD Graphics", 12100)], 12.0);
        assert_eq!(choose(&half, &MODEL), FAST);
        // No card at all, nothing known at all.
        assert_eq!(choose(&computer(vec![], &[], 12.0), &MODEL), FAST);
        assert_eq!(choose(&Facts::default(), &MODEL), Way::Processor { copy: false, modern: false });
    }

    #[test]
    fn a_card_under_another_name_is_known_by_its_memory() {
        let cards = vec![card("AMD Radeon(TM) Graphics", 0.5, 0.2), card("Radeon RX 580 Series", 8.0, 1.0)];
        let listed = [("AMD Radeon(TM) Graphics", 16000), ("AMD RADV POLARIS10", 8192)];
        assert_eq!(choose(&computer(cards, &listed, 12.0), &MODEL), on("Vulkan1", ALL));
        // Windows does not say what is taken: a third is assumed, and the
        // time limit does the rest.
        assert_eq!(choose(&computer(vec![card("A", 8.0, None)], &[("A", 8192)], 12.0), &MODEL), on("Vulkan0", ALL));
        assert_eq!(choose(&computer(vec![card("A", 2.5, None)], &[("A", 2560)], 12.0), &MODEL), FAST);
    }

    #[test]
    fn little_memory_and_old_processors() {
        // 8 GB in all, 3 of them free.
        assert_eq!(choose(&computer(vec![], &[], 3.0), &MODEL), LEAN);
        let mut old = computer(vec![], &[], 12.0);
        (old.modern, old.cores) = (false, 2);
        assert_eq!(choose(&old, &MODEL), Way::Processor { copy: true, modern: false });
        assert_eq!((threads(&old), threads(&computer(vec![], &[], 1.0)), threads(&Facts::default())), (2, 4, 1));
    }

    #[test]
    fn the_list_of_devices_is_read() {
        let text = "Available devices:\r\n  Vulkan0: Intel(R) Graphics (18347 MiB, 17579 MiB free)\r\n  Vulkan1: NVIDIA GeForce RTX 5070 Laptop GPU (7891 MiB, 7123 MiB free)\r\n";
        let list = read_devices(text);
        assert_eq!(list, [Device { id: "Vulkan0".into(), name: "Intel(R) Graphics".into(), mib: 18347 }, Device { id: "Vulkan1".into(), name: "NVIDIA GeForce RTX 5070 Laptop GPU".into(), mib: 7891 }]);
        assert!(read_devices("Available devices:\n  (none)\nVulkan: x (1 MiB)\nerror: Vulkan (oops)\n  CUDA0: NVIDIA (8000 MiB, 7000 MiB free)").is_empty());
    }

    /// This computer, whatever it has: the questions to Windows are answered
    /// without harm, and quickly.
    #[test]
    fn this_computer_can_be_asked() {
        let start = std::time::Instant::now();
        let facts = facts(true, Vec::new);
        println!("{facts:?} in {:?}", start.elapsed());
        #[cfg(windows)]
        assert!(facts.memory > 0 && facts.cores > 0 && facts.cores <= std::thread::available_parallelism().unwrap().get());
        assert!(facts.cards.iter().all(|c| !c.name.is_empty() && c.taken.is_none_or(|t| t < 1 << 40)));
    }
}
