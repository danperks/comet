//! The sidebar as you had it in the app this one replaces: the first time a
//! beta opens, what `ui-settings.json` says of the sidebar becomes its own
//! `ui.persist` values. Only what it has no value for yet, so what you've
//! changed here stays, and a value once carried is its own from then on.
//!
//! Pinned chats and sections aren't here: the engine keeps them, for either app.
//! (Forge: Link previews comes with it, its one setting that fetches.)
//!
//! The fleet's build of that app (the fork, `bc422ebff` crates/ui
//! settings.rs) had view options this one doesn't have yet, and they come
//! across as the nearest thing it does have, so nobody's sidebar opens
//! regrouped:
//! - Its two Location switches, Workspace and Machine, come across as
//!   themselves (Forge's `forge_sidebar_…`, below) and as this app's one
//!   Location, which follows them: on unless both were off.
//! - Title first is how every row here is laid out. The remote icon and
//!   side chats have no switch here: they show as this app shows them.

use std::path::Path;

use serde_json::{Value as Json, json};

const SIDEBAR: &str = "screens%2Fshell%2Fsidebar.luau%3A%3Ashell_sidebar_";
const FORGE_SIDEBAR: &str = "screens%2Fshell%2Fsidebar.luau%3A%3Aforge_sidebar_";
const VIEW: &str = "screens%2Fshell%2Fview.luau%3A%3Ashell_";
/// Forge (sound-pack): Settings → Notifications' Cuelume switches
/// (ui/screens/settings/forge_sound_pack.luau).
const FORGE_SOUNDS: &str = "screens%2Fsettings%2Fforge_sound_pack.luau%3A%3Aforge_sounds_";
/// Forge (link-previews): Settings → General → Link previews
/// (ui/screens/settings/forge_link_previews.luau).
const FORGE_LINK_PREVIEWS: &str = "screens%2Fsettings%2Fforge_link_previews.luau%3A%3Aforge_link_previews.json";

/// `settings` (`ui-settings.json`) as files of `ui.persist`, each a name and
/// its value; only what it says and this app has.
fn carried(settings: &Json) -> Vec<(String, Json)> {
    let mut out = Vec::new();
    let sidebar = |name: &str| format!("{SIDEBAR}{name}.json");
    for (from, to) in [
        ("sidebarCompact", "compact"),
        ("sidebarShowProjectIcon", "show_project_icon"),
        ("sidebarShowHarness", "show_harness"),
        ("sidebarShowBranch", "show_branch"),
        ("sidebarShowPullRequest", "show_pr"),
        ("sidebarShowProjectFilter", "show_project_filter"),
        ("sidebarShowArchived", "show_archived"),
    ] {
        if let Some(on) = settings[from].as_bool() {
            out.push((sidebar(to), json!(on)));
        }
    }
    // Forge: the fork's own switches, kept under its own names
    // (`forge_sidebar_…`): Workspace and Machine (sidebar-location), Last
    // active (sidebar-activity).
    let forge = |name: &str| format!("{FORGE_SIDEBAR}{name}.json");
    for (from, to) in [
        ("sidebarShowProjectLabel", "show_workspace"),
        ("sidebarShowMachineLabel", "show_machine"),
        // (sidebar-activity.)
        ("sidebarShowActivity", "show_activity"),
        // (sidebar-status-dot.)
        ("sidebarStatusDot", "status_dot"),
    ] {
        if let Some(on) = settings[from].as_bool() {
            out.push((forge(to), json!(on)));
        }
    }
    // Forge (sound-pack): the Cuelume chimes and the interface's cues, off
    // for someone who had switched them off.
    for (from, to) in [("cuelumeSounds", "cuelume"), ("interfaceSounds", "interface")] {
        if let Some(on) = settings[from].as_bool() {
            out.push((format!("{FORGE_SOUNDS}{to}.json"), json!(on)));
        }
    }
    if let Some(width) = settings["sidebarWidth"].as_f64() {
        out.push((sidebar("width"), json!(width)));
    }
    match settings["sidebarSort"].as_str() {
        Some("lastUpdated") => out.push((sidebar("sort"), json!("updated"))),
        Some("created") => out.push((sidebar("sort"), json!("created"))),
        _ => {}
    }
    match settings["sidebarOrganization"].as_str() {
        Some("byProject") => out.push((sidebar("organize"), json!(["project"]))),
        Some("byDevice") => out.push((sidebar("organize"), json!(["device"]))),
        Some("inOneList") => out.push((sidebar("organize"), json!([]))),
        // Forge (sidebar-buckets): the fork's bucketed views, each its one level.
        Some("byLastUpdated") => out.push((sidebar("organize"), json!(["updated"]))),
        Some("byCreated") => out.push((sidebar("organize"), json!(["created"]))),
        Some("byStatus") => out.push((sidebar("organize"), json!(["status"]))),
        _ => {}
    }
    // The fork's Workspace and Machine switches: either on shows where a
    // chat is (one not said was on).
    let label = |key: &str| settings[key].as_bool();
    match (label("sidebarShowProjectLabel"), label("sidebarShowMachineLabel")) {
        (None, None) => {}
        (project, machine) => out.push((sidebar("show_location"), json!(project.unwrap_or(true) || machine.unwrap_or(true)))),
    }
    if let Some(shut) = settings["sidebarCollapsed"].as_bool() {
        out.push((format!("{VIEW}collapsed.json"), json!(shut)));
    }
    // Forge (link-previews): whoever had turned it on keeps it on.
    if let Some(on) = settings["linkPreviews"].as_bool() {
        out.push((FORGE_LINK_PREVIEWS.to_string(), json!(on)));
    }
    out
}

/// Writes into `state` (the app window's `ui.persist` folder) what `settings`
/// says and `state` has no value for. A setting that can't be written is left
/// at its default.
fn carry_into(state: &Path, settings: &Json) {
    let wanted = carried(settings);
    if wanted.is_empty() || std::fs::create_dir_all(state).is_err() {
        return;
    }
    for (name, value) in wanted {
        let file = state.join(name);
        if !file.exists() {
            let _ = std::fs::write(file, value.to_string());
        }
    }
}

/// Before the main window's scripts first read them.
pub fn carry(ui_settings: Option<&Path>, state: Option<&Path>) {
    let (Some(from), Some(state)) = (ui_settings, state) else { return };
    let Some(settings) = std::fs::read(from).ok().and_then(|bytes| serde_json::from_slice::<Json>(&bytes).ok()) else {
        return;
    };
    carry_into(state, &settings);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(state: &Path, name: &str) -> Json {
        serde_json::from_slice(&std::fs::read(state.join(format!("{SIDEBAR}{name}.json"))).unwrap()).unwrap()
    }

    #[test]
    fn the_sidebar_comes_across_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let settings = json!({
            "sidebarOrganization": "byDevice", "sidebarSort": "created", "sidebarCompact": false,
            "sidebarShowHarness": false, "sidebarShowPullRequest": false, "sidebarWidth": 293.5,
            "sidebarCollapsed": true,
        });
        carry_into(dir.path(), &settings);
        assert_eq!(read(dir.path(), "organize"), json!(["device"]));
        assert_eq!(read(dir.path(), "sort"), json!("created"));
        assert_eq!(read(dir.path(), "compact"), json!(false));
        assert_eq!(read(dir.path(), "show_harness"), json!(false));
        assert_eq!(read(dir.path(), "show_pr"), json!(false));
        assert_eq!(read(dir.path(), "width"), json!(293.5));
        assert!(dir.path().join(format!("{VIEW}collapsed.json")).exists());
        // What it doesn't say stays at this app's default.
        assert!(!dir.path().join(format!("{SIDEBAR}show_branch.json")).exists());
    }

    /// The fleet's build had view options this app doesn't: each comes
    /// across as the nearest thing it has.
    #[test]
    fn the_fork_s_view_options_come_across_as_the_nearest_here() {
        let carried_from = |settings: Json| {
            let dir = tempfile::tempdir().unwrap();
            carry_into(dir.path(), &settings);
            dir
        };
        // An Organize it has never heard of: this app's default.
        let dir = carried_from(json!({ "sidebarOrganization": "byMoon" }));
        assert!(!dir.path().join(format!("{SIDEBAR}organize.json")).exists());

        // Workspace and Machine are this app's Location too: on unless both
        // were off.
        for (project, machine, shown) in [(true, false, true), (false, true, true), (true, true, true), (false, false, false)] {
            let dir = carried_from(json!({ "sidebarShowProjectLabel": project, "sidebarShowMachineLabel": machine }));
            assert_eq!(read(dir.path(), "show_location"), json!(shown), "{project} {machine}");
        }
        // (One not said was on.)
        let dir = carried_from(json!({ "sidebarShowMachineLabel": false }));
        assert_eq!(read(dir.path(), "show_location"), json!(true));
        // Neither said (upstream's app): this app's default.
        let dir = carried_from(json!({ "sidebarCompact": true }));
        assert!(!dir.path().join(format!("{SIDEBAR}show_location.json")).exists());

        // What has no switch here is left alone, and breaks nothing.
        let dir = carried_from(json!({
            "sidebarTitleFirst": true, "sidebarShowRemoteIcon": false, "sidebarShowSideChats": true,
            "sidebarGrouped": false,
        }));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Forge (sidebar-buckets): Last updated, Created and Status come across,
    /// each with the Sort it had inside its buckets.
    #[test]
    fn a_bucketed_view_comes_across() {
        for (was, now) in [("byLastUpdated", "updated"), ("byCreated", "created"), ("byStatus", "status")] {
            let dir = tempfile::tempdir().unwrap();
            carry_into(dir.path(), &json!({ "sidebarOrganization": was, "sidebarSort": "created" }));
            assert_eq!(read(dir.path(), "organize"), json!([now]), "{was}");
            assert_eq!(read(dir.path(), "sort"), json!("created"), "{was}");
        }
    }

    /// Forge: the fork's own switches come across under their own names.
    #[test]
    fn the_forks_switches_come_across() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| -> Option<Json> {
            serde_json::from_slice(&std::fs::read(dir.path().join(format!("{FORGE_SIDEBAR}{name}.json"))).ok()?).ok()
        };
        carry_into(dir.path(), &json!({ "sidebarShowProjectLabel": false, "sidebarShowMachineLabel": true }));
        assert_eq!(read("show_workspace"), Some(json!(false)));
        assert_eq!(read("show_machine"), Some(json!(true)));
        // (sidebar-activity.)
        assert_eq!(read("show_activity"), None);
        carry_into(dir.path(), &json!({ "sidebarShowActivity": false }));
        assert_eq!(read("show_activity"), Some(json!(false)));
        // (sidebar-status-dot.)
        carry_into(dir.path(), &json!({ "sidebarStatusDot": true }));
        assert_eq!(read("status_dot"), Some(json!(true)));
    }

    /// Forge (sound-pack): the sound pack's two switches come across as
    /// they were set; never set, they stay this app's default (on).
    #[test]
    fn the_sound_pack_s_switches_come_across() {
        let dir = tempfile::tempdir().unwrap();
        let read = |name: &str| -> Option<Json> {
            serde_json::from_slice(&std::fs::read(dir.path().join(format!("{FORGE_SOUNDS}{name}.json"))).ok()?).ok()
        };
        carry_into(dir.path(), &json!({ "interfaceSounds": false, "soundEnabled": true }));
        assert_eq!(read("interface"), Some(json!(false)));
        assert_eq!(read("cuelume"), None);
        carry_into(dir.path(), &json!({ "cuelumeSounds": false, "interfaceSounds": true }));
        assert_eq!(read("cuelume"), Some(json!(false)));
        // (Carried once: what's here now is this app's own.)
        assert_eq!(read("interface"), Some(json!(false)));
        // The file the switches persist to (`ui.persist` names it for the
        // module and the state).
        assert!(dir.path().join("screens%2Fsettings%2Fforge_sound_pack.luau%3A%3Aforge_sounds_interface.json").exists());
    }

    /// Forge (link-previews): Link previews comes across as it was set, and
    /// stays off for whoever never set it.
    #[test]
    fn link_previews_come_across_as_they_were_set() {
        let dir = tempfile::tempdir().unwrap();
        let read = || -> Option<Json> { serde_json::from_slice(&std::fs::read(dir.path().join(FORGE_LINK_PREVIEWS)).ok()?).ok() };
        carry_into(dir.path(), &json!({ "sidebarCompact": true }));
        assert_eq!(read(), None);
        carry_into(dir.path(), &json!({ "linkPreviews": true }));
        assert_eq!(read(), Some(json!(true)));
        // (Turned off here since: it stays off.)
        std::fs::write(dir.path().join(FORGE_LINK_PREVIEWS), "false").unwrap();
        carry_into(dir.path(), &json!({ "linkPreviews": true }));
        assert_eq!(read(), Some(json!(false)));
    }

    #[test]
    fn what_you_changed_here_stays() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join(format!("{SIDEBAR}sort.json"));
        std::fs::write(&mine, "\"updated\"").unwrap();
        carry_into(dir.path(), &json!({ "sidebarSort": "created", "sidebarCompact": false }));
        assert_eq!(read(dir.path(), "sort"), json!("updated"));
        assert_eq!(read(dir.path(), "compact"), json!(false));
    }

    #[test]
    fn no_file_or_a_broken_one_carries_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        carry(Some(&dir.path().join("missing.json")), Some(&state));
        assert!(!state.exists());
        let broken = dir.path().join("broken.json");
        std::fs::write(&broken, "{").unwrap();
        carry(Some(&broken), Some(&state));
        assert!(!state.exists());
    }
}
