use super::*;
use Action::*;

#[test]
fn everest_press_release_and_combined_reports() {
    let mut events = Vec::new();
    let data = [
        3, 0, 0, 0, 5, 0, 0, 0, 1, 233, 0, 1, 0, 0, 1, 234, 0, 1, 226, 0, 1, 0, 0,
    ];
    for len in 0..data.len() {
        parse_hid(&data[..len], |a| events.push(a));
    }
    assert!(events.is_empty());
    parse_hid(&data, |a| events.push(a));
    parse_hid(&[2, 0, 0, 0, 1, 0, 0, 0, 234, 0], |a| events.push(a));
    assert_eq!(events, [Next, Prev, PlayPause, Prev]);
}
#[test]
fn both_sides_match_delayed_reports_only_inside_450ms() {
    for k in [VK_LCONTROL, VK_RCONTROL] {
        for delay in [0, 7, 8, 9, 449, 450, 451, 2000] {
            let mut c = Chord::default();
            c.key(k.0, true, 10);
            c.key(k.0, false, 6100);
            let r = c.knob(Next, false, 6100 + delay);
            assert_eq!(r.action, (delay <= 450).then_some(Next));
            assert_eq!(r.consume, delay <= 450);
            assert_eq!(r.restore_ms, if delay <= 450 { 260 } else { 0 });
        }
    }
}
#[test]
fn normal_volume_copy_and_mute_do_not_arm_track_switch() {
    let mut c = Chord::default();
    for a in [Next, Prev, PlayPause] {
        assert_eq!(c.knob(a, false, 500), Decision::default());
    }
    c.key(VK_LCONTROL.0, true, 600);
    c.key(b'C' as u16, true, 650);
    c.key(VK_LCONTROL.0, false, 690);
    assert_eq!(c.knob(Next, false, 698), Decision::default());
    c.key(VK_LCONTROL.0, true, 700);
    assert_eq!(c.knob(PlayPause, true, 722).action, Some(PlayPause));
    assert_eq!(c.key(VK_LCONTROL.0, false, 765).restore_ms, 220);
    assert_eq!(c.knob(Next, false, 776).action, None);
    assert_eq!(c.knob(Prev, false, 1000), Decision::default());
}
#[test]
fn duplicate_hook_and_raw_restore_but_do_not_skip_twice() {
    let mut c = Chord::default();
    c.key(VK_RCONTROL.0, true, 1);
    assert_eq!(c.knob(Prev, true, 100).action, Some(Prev));
    let duplicate = c.knob(Prev, true, 108);
    assert!(duplicate.consume && duplicate.restore_ms > 0 && duplicate.action.is_none());
    assert_eq!(c.knob(Next, true, 449).action, None);
    assert_eq!(c.knob(Next, true, 450).action, Some(Next));
    assert_eq!(c.knob(PlayPause, true, 455).action, Some(PlayPause));
    assert_eq!(c.knob(PlayPause, true, 460).action, None);
}
#[test]
fn hotkeys_match_legacy_bindings() {
    let actual = HOTKEYS.map(|(mods, vk, a)| (mods.0, vk, a));
    assert_eq!(
        actual,
        [
            (3, 0x27, Next),
            (3, 0x25, Prev),
            (3, 0x20, PlayPause),
            (1, 0x66, Next),
            (1, 0x64, Prev),
            (1, 0x65, PlayPause)
        ]
    );
}
