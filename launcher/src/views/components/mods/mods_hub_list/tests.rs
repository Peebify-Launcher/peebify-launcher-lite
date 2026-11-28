// ------------ Mods Library Lists Tests ------------
// The three sorts, what the switch does for each profile, and which menu items a row offers.

use super::*;
use crate::views::lib::ipc_mods::ModSource;

fn entry(id: &str, name: &str) -> ModEntry {
    ModEntry { mod_id: id.to_string(), name: name.to_string(), enabled: true, ..ModEntry::default() }
}

fn ids(list: &[ModEntry]) -> Vec<&str> {
    list.iter().map(|m| m.mod_id.as_str()).collect()
}

#[test]
fn sorts_by_name_newest_and_largest() {
    let mut a = entry("a", "Bow");
    a.installed_at = Some("2026-01-02".to_string());
    a.size_bytes = Some(10.0);
    let mut b = entry("b", "axe");
    b.installed_at = Some("2026-03-01".to_string());
    let mut c = entry("c", "Cap");
    c.size_bytes = Some(50.0);
    let d = entry("d", "Arc");
    let list = vec![a, b, c, d];
    assert_eq!(ids(&sort_mods(&list, SortKey::Name)), ["d", "b", "a", "c"]);
    assert_eq!(ids(&sort_mods(&list, SortKey::Newest)), ["b", "a", "d", "c"]);
    assert_eq!(ids(&sort_mods(&list, SortKey::Largest)), ["c", "a", "b", "d"]);
    assert_eq!(sort_options().len(), 3);
}

#[test]
fn the_switch_enables_mods_unless_another_profile_is_shown() {
    let mod_entry = entry("a", "Bow");
    let profile = ModProfile { id: "p".to_string(), name: "Raid".to_string(), ..ModProfile::default() };
    let (none, set) = (HashSet::new(), HashSet::from(["a".to_string()]));
    let (switch, toggle) = toggle_for(&mod_entry, None, false, false, &set, &none);
    assert_eq!((switch, toggle.checked, toggle.disabled), (Switch::Enable, true, true));
    let (switch, toggle) = toggle_for(&mod_entry, Some(&profile), true, false, &none, &none);
    assert_eq!((switch, toggle.disabled), (Switch::Enable, false));
    let (switch, toggle) = toggle_for(&mod_entry, Some(&profile), false, true, &none, &set);
    assert_eq!((switch, toggle.checked, toggle.disabled), (Switch::Include, true, true));
}

#[test]
fn the_menu_offers_the_profile_move_browse_and_uninstall() {
    let mut mod_entry = entry("a", "Bow");
    let profile = ModProfile { id: "p".to_string(), name: "Raid".to_string(), ..ModProfile::default() };
    let none = HashSet::new();
    let menu = menu_for(&mod_entry, false, Some(&profile), false, &none, true);
    assert_eq!(menu, [RowAction::AddToProfile("Raid".to_string()), RowAction::Uninstall]);
    mod_entry.source = ModSource { gb_mod_id: Some(5.0), ..ModSource::default() };
    let menu = menu_for(&mod_entry, true, Some(&profile), false, &none, true);
    assert_eq!(menu, [RowAction::RemoveFromProfile, RowAction::ShowInBrowse, RowAction::Uninstall]);
    let menu = menu_for(&mod_entry, false, Some(&profile), true, &none, false);
    assert_eq!(menu, [RowAction::Uninstall]);
    assert!(menu_item(&RowAction::Uninstall).danger && !menu_item(&RowAction::ShowInBrowse).danger);
}
