//! Bluetooth devices: what each one is, and which of the batteries Windows knows belongs to it.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DeviceKind {
    #[default]
    Other,
    Headphones,
    Speaker,
    Keyboard,
    Mouse,
    Gamepad,
    Phone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bluetooth {
    pub name: String,
    pub connected: bool,
    pub battery: Option<u8>,
    pub kind: DeviceKind,
    /// Its number in Windows; 0 if it has none.
    pub container: u128,
    /// Whether it can be asked to connect. Whatever makes no sound decides that for itself.
    pub audio: bool,
}

/// One way a device is paired. Many are there twice, once for each sort of Bluetooth.
#[derive(Clone, Debug, Default)]
pub struct Paired {
    pub name: String,
    pub connected: bool,
    pub low_energy: bool,
    /// The same number on everything that belongs to one device; 0 if Windows does not know.
    pub container: u128,
    pub kind: DeviceKind,
}
/// A battery, with the name and the number of what it was found on.
#[derive(Clone, Debug, Default)]
pub struct Level {
    pub name: String,
    pub container: u128,
    pub percent: u8,
}

/// The kind of a device from the numbers it introduces itself with: its class, or its appearance with low energy.
pub fn kind(class: Option<(u16, u16)>, appearance: Option<u16>) -> DeviceKind {
    match class {
        Some((2, _)) => return DeviceKind::Phone,
        Some((4, 5 | 7 | 8 | 10)) => return DeviceKind::Speaker,
        Some((4, _)) => return DeviceKind::Headphones,
        // The upper two bits say keyboard or mouse. One that is both counts as a keyboard.
        Some((5, m)) if m & 0x10 != 0 => return DeviceKind::Keyboard,
        Some((5, m)) if m & 0x20 != 0 => return DeviceKind::Mouse,
        Some((5, m)) if matches!(m & 0xF, 1 | 2) => return DeviceKind::Gamepad,
        _ => {}
    }
    match appearance.unwrap_or(0) {
        0x040..=0x07F => DeviceKind::Phone,
        0x3C1 => DeviceKind::Keyboard,
        0x3C2 => DeviceKind::Mouse,
        0x3C3 | 0x3C4 => DeviceKind::Gamepad,
        0x840..=0x87F => DeviceKind::Speaker,
        0x940..=0x97F => DeviceKind::Headphones,
        _ => DeviceKind::Other,
    }
}

/// Every device once, those that are connected first. `sound` are the outputs and microphones that belong to one of them, and
/// whether each is there right now.
pub fn devices(paired: Vec<Paired>, levels: &[Level], sound: &[(u128, bool)]) -> Vec<Bluetooth> {
    let mut all: Vec<(Bluetooth, Vec<Paired>)> = vec![];
    let join = |d: &mut Bluetooth, ways: &mut Vec<Paired>, p: Paired| {
        d.connected |= p.connected;
        if d.kind == DeviceKind::Other {
            d.kind = p.kind;
        }
        ways.push(p);
    };
    for p in paired.into_iter().filter(|p| !p.name.is_empty()) {
        // By their number first, so that a name does not take what belongs to another device of the model.
        let same = |o: &Paired| p.container != 0 && o.container == p.container;
        match all.iter_mut().find(|(_, ways)| ways.iter().any(same) && !ways.iter().any(|o| o.low_energy == p.low_energy)) {
            Some((d, ways)) => join(d, ways, p),
            None => all.push((Bluetooth { name: p.name.clone(), connected: p.connected, kind: p.kind, ..Default::default() }, vec![p])),
        }
    }
    // Some have two numbers or none. Then two of the same name are one device if each is of the other sort and there is no
    // third. Otherwise somebody has two of a model.
    let mut i = 0;
    while i < all.len() {
        if all[i].1.len() == 1 {
            let p = &all[i].1[0];
            let mut same = all.iter().enumerate().filter(|(j, (_, ways))| *j != i && ways.len() == 1 && ways[0].name == p.name);
            if let Some((j, (_, ways))) = same.next() {
                if j > i && ways[0].low_energy != p.low_energy && same.next().is_none() {
                    let (_, mut ways) = all.remove(j);
                    let (d, own) = &mut all[i];
                    join(d, own, ways.pop().unwrap());
                }
            }
        }
        i += 1;
    }
    for (d, ways) in &mut all {
        let numbers = || ways.iter().map(|p| p.container).filter(|n| *n != 0);
        let ends: Vec<_> = sound.iter().filter(|e| numbers().any(|n| n == e.0)).collect();
        d.container = ends.first().map(|e| e.0).or(numbers().next()).unwrap_or(0);
        d.audio = !ends.is_empty();
        if d.audio {
            // Only the sound tells whether headphones are connected: the other half of them may stay with us without it.
            d.connected = ends.iter().any(|e| e.1);
        }
    }
    for l in levels.iter().filter(|l| l.percent <= 100) {
        let here = |(_, ways): &(Bluetooth, Vec<Paired>)| ways.iter().any(|p| l.container != 0 && p.container == l.container);
        // Some are only known by a name that begins like that of the device. Where it fits two as well, it is nobody's.
        // One that belongs to a device which is away is not that of its twin.
        let at = all.iter().position(here).or_else(|| {
            let like = || all.iter().enumerate().filter(|(_, (d, _))| d.connected && l.name.starts_with(&d.name));
            let longest = like().map(|(_, (d, _))| d.name.len()).max()?;
            let mut best = like().filter(|(_, (d, _))| d.name.len() == longest);
            let (i, (d, _)) = best.next()?;
            (best.next().is_none() && d.battery.is_none()).then_some(i)
        });
        if let Some(i) = at.filter(|&i| all[i].0.connected) {
            all[i].0.battery = Some(l.percent);
        }
    }
    let mut all: Vec<Bluetooth> = all.into_iter().map(|(d, _)| d).collect();
    all.sort_by_key(|d| (!d.connected, d.name.to_lowercase()));
    all
}

/// In order of preference when a mouse reports through more than one interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Transport {
    Bluetooth,
    Wireless24,
    Wired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidDevice {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub transport: Transport,
    pub connected: bool,
    pub battery: Option<u8>,
    pub charging: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeripheralBattery {
    pub name: String,
    pub kind: DeviceKind,
    pub transport: Transport,
    pub percent: u8,
    pub charging: Option<bool>,
}

impl Bluetooth {
    pub fn is_audio(&self) -> bool {
        self.audio || matches!(self.kind, DeviceKind::Headphones | DeviceKind::Speaker)
    }

    pub fn battery_view(&self) -> Option<PeripheralBattery> {
        let percent = self.battery.filter(|&v| self.connected && v <= 100)?;
        Some(PeripheralBattery { name: self.name.clone(), kind: self.kind, transport: Transport::Bluetooth, percent, charging: None })
    }
}

impl HidDevice {
    pub fn battery_view(&self) -> Option<PeripheralBattery> {
        let percent = self.battery.filter(|&v| self.connected && v <= 100)?;
        Some(PeripheralBattery { name: self.name.clone(), kind: self.kind, transport: self.transport, percent, charging: self.charging })
    }
}

fn mouse_model(d: &PeripheralBattery) -> Option<(String, bool)> {
    if d.kind != DeviceKind::Mouse {
        return None;
    }
    let name = d.name.trim().to_lowercase();
    let base = ["_2.4g", " 2.4g", "_bt", " bt", "_usb", "_wired"].iter().find_map(|s| name.strip_suffix(s));
    let model = base.unwrap_or(&name).trim();
    (!model.is_empty()).then(|| (model.into(), base.is_some()))
}

/// Keep the pairings intact. Only the bar combines different modes of the same mouse.
pub fn peripheral_rings(bt: &[Bluetooth], hid: &[HidDevice]) -> Vec<PeripheralBattery> {
    let bluetooth = bt.iter().filter_map(|d| Some((d.battery_view()?, d.is_audio())));
    let usb = hid.iter().filter_map(|d| Some((d.battery_view()?, matches!(d.kind, DeviceKind::Headphones | DeviceKind::Speaker))));
    let all: Vec<_> = bluetooth.chain(usb).collect();
    let mut models = std::collections::BTreeMap::<_, Vec<_>>::new();
    for (i, (d, _)) in all.iter().enumerate() {
        if let Some((model, suffix)) = mouse_model(d) {
            models.entry(model).or_default().push((d.transport, i, suffix));
        }
    }
    let mut left: Vec<_> = (0..all.len()).collect();
    for modes in models.values_mut() {
        if modes.len() < 2 || !modes.iter().any(|m| m.2) {
            continue;
        }
        modes.sort_by_key(|m| m.0);
        // Two of one model in the same mode make a name match ambiguous.
        if modes.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            continue;
        }
        modes.pop(); // Keep the preferred mode.
        left.retain(|&i| !modes.iter().any(|m| m.1 == i));
    }
    // Reserve one place each for mouse and sound, then preserve the order of the other survivors.
    let mut chosen = vec![];
    for mouse in [true, false] {
        let fits = |i: usize| if mouse { all[i].0.kind == DeviceKind::Mouse } else { all[i].1 };
        if let Some(at) = (0..left.len()).filter(|&j| fits(left[j])).min_by_key(|&j| all[left[j]].0.percent) {
            chosen.push(left.remove(at));
        }
    }
    while chosen.len() + left.len() > 3 {
        let fullest = (0..left.len()).max_by_key(|&j| all[left[j]].0.percent).unwrap();
        left.remove(fullest);
    }
    chosen.into_iter().chain(left).map(|i| all[i].0.clone()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paired(name: &str, container: u128, low_energy: bool, connected: bool) -> Paired {
        Paired { name: name.into(), container, low_energy, connected, kind: DeviceKind::Other }
    }
    fn level(name: &str, container: u128, percent: u8) -> Level {
        Level { name: name.into(), container, percent }
    }
    fn found(paired: Vec<Paired>, levels: &[Level]) -> Vec<(String, bool, Option<u8>)> {
        devices(paired, levels, &[]).into_iter().map(|d| (d.name, d.connected, d.battery)).collect()
    }
    #[test]
    fn numbers_say_what_a_device_is() {
        assert_eq!([kind(Some((4, 1)), None), kind(Some((4, 6)), None), kind(Some((4, 5)), None)], [DeviceKind::Headphones, DeviceKind::Headphones, DeviceKind::Speaker]);
        assert_eq!(
            [kind(Some((5, 0x10)), None), kind(Some((5, 0x20)), None), kind(Some((5, 0x30)), None), kind(Some((5, 2)), None)],
            [DeviceKind::Keyboard, DeviceKind::Mouse, DeviceKind::Keyboard, DeviceKind::Gamepad]
        );
        assert_eq!(
            [kind(None, Some(0x3C2)), kind(Some((0, 0)), Some(0x941)), kind(None, Some(0x3C4)), kind(None, None)],
            [DeviceKind::Mouse, DeviceKind::Headphones, DeviceKind::Gamepad, DeviceKind::Other]
        );
    }
    #[test]
    fn a_device_paired_both_ways_is_one() {
        let v = found(vec![paired("Buds", 7, false, false), paired("LE_Buds", 7, true, true), paired("Pen", 0, false, true), paired("Pen", 0, true, false)], &[]);
        assert_eq!(v, [("Buds".into(), true, None), ("Pen".into(), true, None)]);
        let two = found(vec![paired("Pad", 1, false, true), paired("Pad", 2, false, true)], &[level("Pad", 2, 40), level("Pad", 1, 90)]);
        assert_eq!(two, [("Pad".into(), true, Some(90)), ("Pad".into(), true, Some(40))], "two of the same model");
    }
    #[test]
    fn two_devices_with_the_same_name_keep_their_own_pairings() {
        let all = [paired("Pad", 1, false, true), paired("Pad", 2, false, true), paired("Pad", 1, true, true), paired("Pad", 2, true, true)];
        let levels = [level("Pad", 2, 40), level("Pad", 1, 90)];
        for order in [[0, 1, 3, 2], [0, 3, 1, 2], [3, 0, 2, 1], [2, 3, 1, 0]] {
            let mut got: Vec<_> = devices(order.map(|i| all[i].clone()).to_vec(), &levels, &[]).into_iter().map(|d| (d.container, d.battery)).collect();
            got.sort_by_key(|d| d.0);
            assert_eq!(got, [(1, Some(90)), (2, Some(40))], "order {order:?}");
        }
    }
    #[test]
    fn an_offline_devices_battery_does_not_belong_to_its_connected_twin() {
        let all = vec![paired("Pad", 1, false, false), paired("Pad", 2, false, true)];
        let got = devices(all, &[level("Pad", 1, 17)], &[]);
        assert_eq!(got.iter().map(|d| (d.container, d.battery)).collect::<Vec<_>>(), [(2, None), (1, None)]);
    }
    #[test]
    fn an_unnamed_identity_does_not_choose_between_identical_devices() {
        let all = vec![paired("Pad", 1, false, true), paired("Pad", 2, false, true)];
        let got = devices(all, &[level("Pad", 0, 40), level("Pad", 1, 90)], &[]);
        assert_eq!(got.iter().map(|d| (d.container, d.battery)).collect::<Vec<_>>(), [(1, Some(90)), (2, None)]);
        let all = vec![paired("Pad", 1, false, true), paired("Pad", 2, false, true), paired("Pad", 3, true, true)];
        assert_eq!(devices(all, &[], &[]).len(), 3, "either could be the other half of the third");
        // A device that was paired once more leaves its old entry behind.
        let all = vec![paired("Pad", 1, false, false), paired("Pad", 2, false, true)];
        let got = devices(all, &[level("Pad", 0, 40)], &[]);
        assert_eq!(got.iter().map(|d| (d.container, d.battery)).collect::<Vec<_>>(), [(2, Some(40)), (1, None)]);
    }
    #[test]
    fn a_battery_finds_its_device() {
        let all = || vec![paired("Desk", 0, false, true), paired("Desk Mouse", 0, true, true), paired("Headphones", 5, false, true), paired("Old", 6, false, false)];
        let v = found(all(), &[level("Desk Mouse HID", 0, 30), level("Anything Hands-Free", 5, 80), level("Old", 6, 50), level("Desk", 0, 255)]);
        assert_eq!(v, [("Desk".into(), true, None), ("Desk Mouse".into(), true, Some(30)), ("Headphones".into(), true, Some(80)), ("Old".into(), false, None)]);
    }
    #[test]
    fn headphones_are_connected_when_their_sound_is() {
        // Paired both ways, and one of them stays connected without any sound. The others have a number for each way.
        let all = vec![paired("Buds", 1, false, false), paired("Buds", 1, true, true), paired("Mouse", 2, true, true), paired("Big", 3, true, false), paired("Big", 4, false, true)];
        let v = devices(all, &[], &[(1, false), (1, false), (4, false), (4, true), (0, true)]);
        assert_eq!(v.iter().map(|d| (d.container, d.audio, d.connected)).collect::<Vec<_>>(), [(4, true, true), (2, false, true), (1, true, false)]);
    }
    #[test]
    fn three_rings_at_most_and_never_without_the_emptiest() {
        let d = |name: &str, connected, battery| Bluetooth { name: name.into(), connected, battery, ..Default::default() };
        let all = [d("a", true, Some(90)), d("b", true, Some(12)), d("c", true, None), d("d", true, Some(100)), d("e", true, Some(50)), d("f", false, Some(1))];
        assert_eq!(peripheral_rings(&all, &[]).iter().map(|d| (d.name.as_str(), d.percent)).collect::<Vec<_>>(), [("a", 90), ("b", 12), ("e", 50)]);
    }
    fn mouse(name: &str, transport: Transport) -> HidDevice {
        HidDevice { id: name.into(), name: name.into(), kind: DeviceKind::Mouse, transport, connected: true, battery: Some(80), charging: Some(transport == Transport::Wired) }
    }
    fn bt(name: &str, kind: DeviceKind, percent: u8) -> Bluetooth {
        Bluetooth { name: name.into(), kind, connected: true, battery: Some(percent), ..Default::default() }
    }
    #[test]
    fn usb_without_bluetooth_and_mouse_mode_preference() {
        let mut hid = vec![mouse("FLOW PRO_2.4G", Transport::Wireless24)];
        assert_eq!(peripheral_rings(&[], &hid)[0].percent, 80);
        let paired = [bt("flow pro_BT", DeviceKind::Mouse, 5)];
        let rings = peripheral_rings(&paired, &hid);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].transport, Transport::Wireless24);
        hid.push(mouse("Flow Pro_Wired", Transport::Wired));
        let rings = peripheral_rings(&paired, &hid);
        assert_eq!(rings.len(), 1);
        assert_eq!((rings[0].transport, rings[0].charging), (Transport::Wired, Some(true)));
        hid[0].connected = false;
        hid[1].battery = None;
        assert!(peripheral_rings(&[], &hid).is_empty());
    }
    #[test]
    fn only_unambiguous_mouse_modes_match() {
        use DeviceKind::*;
        let hid = [mouse("Flow 2.4G", Transport::Wireless24)];
        let paired = bt("FLOW BT", Mouse, 30);
        assert_eq!(peripheral_rings(std::slice::from_ref(&paired), &hid).len(), 1);
        assert_eq!(peripheral_rings(&[paired.clone(), paired], &hid).len(), 3);
        assert_eq!(peripheral_rings(&[bt("Flow Pro_BT", Mouse, 10), bt("Flow_BT", Keyboard, 20)], &hid).len(), 3);
        assert_eq!(peripheral_rings(&[bt("_BT", Mouse, 5)], &[mouse("_USB", Transport::Wired)]).len(), 2);
        assert_eq!(peripheral_rings(&[bt("Flow", Mouse, 5)], &[mouse("Flow_USB", Transport::Wired)]).len(), 1);
    }
    #[test]
    fn mouse_and_audio_get_first_choice() {
        use DeviceKind::*;
        let mut audio = bt("Buds", Other, 60);
        audio.audio = true;
        let paired = [bt("USTA", Phone, 2), bt("Keys", Keyboard, 1), bt("Ear", Headphones, 89), bt("Desk", Mouse, 99), audio];
        let rings = peripheral_rings(&paired, &[mouse("Flow", Transport::Wireless24)]);
        assert_eq!(rings.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Flow", "Buds", "Keys"]);
    }
}
