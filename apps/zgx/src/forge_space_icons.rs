//! Forge (project-icons): a project's real icon, as the engine of the device
//! that holds it picks it (`GetSpaceIcon`, crates/engine/src/space_icons.rs):
//! an Xcode app icon, an Android launcher icon, a Tauri or Electron
//! packaging icon, or the favicon a nested frontend's own page declares. One
//! pick for every viewer, the phone included, where the fixed paths
//! `files.artwork` read before found only a logo at a repository's root.
//!
//! `files.artwork` (src/files.rs) asks through this first:
//!
//!   request   `{ spaceId, raster: true, known? }`. `raster`: an SVG comes
//!             drawn as a PNG, by the engine. `known`: the fingerprint of
//!             the icon kept here, so one that hasn't changed costs a few
//!             bytes (`unchanged`) and no file.
//!   take      the answer: the icon's file here, none (the engine looked
//!             and found nothing: the project's initial shows), or
//!             unanswered (an engine from before the call, or one that
//!             couldn't be asked with nothing kept: the fixed paths, as
//!             before).
//!
//! An icon is kept as `<data>/project-icon-cache/<space>.<fingerprint>.<ext>`
//! (`<space>` a hash of the project's id), so the next launch asks by the
//! fingerprint in the name and reads no bytes again. A project with no icon
//! is remembered for the run only.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use serde_json::{Map, Value as Json};
use sha2::{Digest, Sha256};

pub(crate) const METHOD: &str = "GetSpaceIcon";

/// What the engine said of a project's icon.
#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
    /// Its icon, a file here.
    Icon(PathBuf),
    /// It looked and the project has none.
    None,
    /// It didn't say: look where the app looked before.
    Unanswered,
}

/// The engine's last verdict on one project.
struct Held {
    fingerprint: String,
    file: Option<PathBuf>,
}

pub(crate) struct Icons {
    dir: PathBuf,
    /// By `key_of` a project's id.
    held: RefCell<HashMap<String, Held>>,
    /// Whether `dir` has been read for what earlier launches kept.
    read: Cell<bool>,
}

thread_local! {
    static ICONS: RefCell<Option<Rc<Icons>>> = const { RefCell::new(None) };
}

/// The app's own, under the engine's data dir (none without one).
pub(crate) fn get() -> Option<Rc<Icons>> {
    ICONS.with(|icons| {
        let mut icons = icons.borrow_mut();
        if icons.is_none() {
            *icons = Some(Rc::new(Icons::at(crate::engine::data_dir()?.join("project-icon-cache"))));
        }
        icons.clone()
    })
}

impl Icons {
    pub(crate) fn at(dir: PathBuf) -> Self {
        Self { dir, held: RefCell::default(), read: Cell::new(false) }
    }

    /// What earlier launches kept, by the names of their files. (One folder
    /// listed, once a launch: no file is opened.)
    fn read(&self) {
        if self.read.replace(true) {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut held = self.held.borrow_mut();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let mut parts = name.split('.');
            if let (Some(key), Some(fingerprint), Some(ext), None) = (parts.next(), parts.next(), parts.next(), parts.next())
                && ext != "part"
            {
                held.entry(key.to_owned())
                    .or_insert(Held { fingerprint: fingerprint.to_owned(), file: Some(entry.path()) });
            }
        }
    }

    /// `params` (a project's `spaceId`, and its device when it's another)
    /// made the question: a raster, and the fingerprint held of it.
    pub(crate) fn request(&self, space: &str, params: &mut Map<String, Json>) {
        self.read();
        params.insert("raster".into(), Json::Bool(true));
        if let Some(held) = self.held.borrow().get(&key_of(space)) {
            params.insert("known".into(), Json::String(held.fingerprint.clone()));
        }
    }

    /// The engine's answer to `request`, its icon kept as a file.
    pub(crate) async fn take(&self, space: &str, reply: Result<Json, String>) -> Verdict {
        let key = key_of(space);
        let kept = || self.held.borrow().get(&key).and_then(|held| held.file.clone());
        let reply = match reply {
            Ok(reply) => reply,
            // (An engine from before the call never kept one for this app.)
            Err(error) if predates(&error) => return Verdict::Unanswered,
            // Not reached: the icon it had, for now.
            Err(_) => return kept().map_or(Verdict::Unanswered, Verdict::Icon),
        };
        if reply["unchanged"].as_bool().unwrap_or(false) {
            return kept().map_or(Verdict::None, Verdict::Icon);
        }
        let fingerprint = reply["fingerprint"].as_str().unwrap_or("").to_owned();
        let icon = &reply["icon"];
        let bytes = icon["base64"].as_str().map(|data| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default()
        });
        let old = kept();
        let new = bytes.map(|bytes| {
            let ext = extension(icon["mime"].as_str().unwrap_or(""));
            (self.dir.join(format!("{key}.{}.{ext}", file_safe(&fingerprint))), bytes)
        });
        let found = new.is_some();
        // (Checked and written off this thread: hundreds of projects answer
        // within the launch's first moments.)
        let file = crate::favicons::off_thread(move || keep(old, new)).await.flatten();
        let mut held = self.held.borrow_mut();
        match file {
            Some(file) => {
                held.insert(key, Held { fingerprint, file: Some(file.clone()) });
                Verdict::Icon(file)
            }
            // One this can't draw, or couldn't keep: not remembered, so it's
            // asked for whole again, never answered "unchanged".
            None if found || fingerprint.is_empty() => {
                held.remove(&key);
                Verdict::None
            }
            None => {
                held.insert(key, Held { fingerprint, file: None });
                Verdict::None
            }
        }
    }
}

/// A project's name in the folder: a hash of its id (an id is the engine's
/// to shape, and a file's name must stay inside the folder).
fn key_of(space: &str) -> String {
    Sha256::digest(space.as_bytes()).iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// A fingerprint as part of a file's name: itself (the engine's are hex), or
/// a stand-in that matches none, which only asks for the icon whole again.
fn file_safe(fingerprint: &str) -> &str {
    let safe = !fingerprint.is_empty()
        && fingerprint.len() <= 64
        && fingerprint.bytes().all(|b| b.is_ascii_alphanumeric());
    if safe { fingerprint } else { "0" }
}

/// (zgx decodes by a file's bytes: the extension is for a look in Finder.)
fn extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/ico" | "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        _ => "img",
    }
}

/// Whether the engine's error says it is from before `GetSpaceIcon`.
fn predates(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    lower.contains("unknown method") || lower.contains("unknownmethod")
}

/// The icon's bytes written as its file (whole or not at all: beside, then
/// moved into place), if `ui.image` can draw them, and the file it replaces
/// removed. Blocking: run off the interface's thread.
fn keep(old: Option<PathBuf>, new: Option<(PathBuf, Vec<u8>)>) -> Option<PathBuf> {
    let written = new.and_then(|(file, bytes)| {
        if bytes.is_empty() || !crate::favicons::drawable(&bytes) {
            return None;
        }
        write(&file, &bytes).ok()?;
        Some(file)
    });
    if let Some(old) = old.filter(|old| written.as_ref() != Some(old)) {
        let _ = std::fs::remove_file(old);
    }
    written
}

fn write(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // (Its own name per writer: two windows may be told of the same icon.)
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let part = file.with_extension(format!("{}-{n}.part", std::process::id()));
    std::fs::write(&part, bytes)?;
    std::fs::rename(&part, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A future run to its end on this thread (its waker unparks it).
    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        struct Unpark(std::thread::Thread);
        impl std::task::Wake for Unpark {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = std::task::Waker::from(std::sync::Arc::new(Unpark(std::thread::current())));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park_timeout(std::time::Duration::from_millis(50));
        }
    }

    /// A one-pixel PNG of that shade.
    fn png(shade: u8) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[shade, 0, 0, 255]).unwrap();
        }
        out
    }

    /// The engine's answer holding an icon.
    fn found(fingerprint: &str, mime: &str, bytes: &[u8]) -> Result<Json, String> {
        use base64::Engine as _;
        Ok(json!({
            "spaceId": "space-1",
            "fingerprint": fingerprint,
            "icon": {
                "kind": "ios",
                "mime": mime,
                "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                "relPath": "App/Assets.xcassets/AppIcon.appiconset/Icon-1024.png",
            },
        }))
    }

    /// What `space` would be asked with.
    fn asked(icons: &Icons, space: &str) -> Json {
        let mut params = Map::new();
        params.insert("spaceId".into(), Json::String(space.into()));
        icons.request(space, &mut params);
        Json::Object(params)
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A project's icon is asked for as a raster and kept as a file here
    /// holding the engine's bytes, named by its fingerprint.
    #[test]
    fn a_projects_icon_is_asked_as_a_raster_and_kept_as_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().join("icons"));
        assert_eq!(asked(&icons, "space-1"), json!({ "spaceId": "space-1", "raster": true }), "nothing known yet");

        let Verdict::Icon(file) = block_on(icons.take("space-1", found("a1b2c3", "image/png", &png(1)))) else {
            panic!("an icon was sent");
        };
        assert_eq!(std::fs::read(&file).unwrap(), png(1));
        assert!(file.starts_with(dir.path().join("icons")), "{file:?}");
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".a1b2c3.png"), "{name}");
        assert_eq!(files(&dir.path().join("icons")), vec![name], "no part left behind");
    }

    /// The fingerprint held goes back as `known`, and `unchanged` is the
    /// same file with no bytes read: in this run, and in the next launch,
    /// which reads the fingerprint from the file's name.
    #[test]
    fn an_icon_held_is_asked_for_by_its_fingerprint_and_kept_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().to_owned());
        let Verdict::Icon(file) = block_on(icons.take("space-1", found("a1b2c3", "image/png", &png(1)))) else {
            panic!("an icon was sent");
        };
        let unchanged = || Ok(json!({ "spaceId": "space-1", "fingerprint": "a1b2c3", "unchanged": true }));

        assert_eq!(asked(&icons, "space-1")["known"], "a1b2c3");
        assert_eq!(asked(&icons, "space-2").get("known"), None, "another project's is its own");
        assert_eq!(block_on(icons.take("space-1", unchanged())), Verdict::Icon(file.clone()));

        let next_launch = Icons::at(dir.path().to_owned());
        assert_eq!(asked(&next_launch, "space-1")["known"], "a1b2c3");
        assert_eq!(block_on(next_launch.take("space-1", unchanged())), Verdict::Icon(file.clone()));
        assert_eq!(std::fs::read(&file).unwrap(), png(1));
    }

    /// A changed icon takes the old one's place: its file goes.
    #[test]
    fn a_changed_icon_replaces_the_one_kept() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().to_owned());
        let Verdict::Icon(first) = block_on(icons.take("space-1", found("a1b2c3", "image/png", &png(1)))) else {
            panic!("an icon was sent");
        };
        let Verdict::Icon(second) = block_on(icons.take("space-1", found("d4e5f6", "image/png", &png(2)))) else {
            panic!("an icon was sent");
        };
        assert_ne!(first, second);
        assert!(!first.exists(), "the old file is removed");
        assert_eq!(std::fs::read(&second).unwrap(), png(2));
        assert_eq!(asked(&icons, "space-1")["known"], "d4e5f6");
        assert_eq!(files(dir.path()).len(), 1);
    }

    /// A project the engine found no icon in has none (its initial shows,
    /// the fixed paths not tried), remembered for the run; one it finds
    /// none in any more loses the file kept.
    #[test]
    fn a_project_with_no_icon_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().to_owned());
        let none = || Ok(json!({ "spaceId": "space-1", "fingerprint": "none" }));
        assert_eq!(block_on(icons.take("space-1", none())), Verdict::None);
        assert_eq!(asked(&icons, "space-1")["known"], "none");
        let unchanged = Ok(json!({ "spaceId": "space-1", "fingerprint": "none", "unchanged": true }));
        assert_eq!(block_on(icons.take("space-1", unchanged)), Verdict::None);

        let Verdict::Icon(file) = block_on(icons.take("space-1", found("a1b2c3", "image/png", &png(1)))) else {
            panic!("an icon was sent");
        };
        assert_eq!(block_on(icons.take("space-1", none())), Verdict::None);
        assert!(!file.exists(), "the icon it had is removed");
    }

    /// An engine from before `GetSpaceIcon` is unanswered (the fixed paths
    /// are read, as before); one that can't be reached is too, unless an
    /// icon is kept, which then stays.
    #[test]
    fn an_engine_that_cannot_answer_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().to_owned());
        for error in ["unknown method: GetSpaceIcon", "Unknown method GetSpaceIcon", "UnknownMethod(\"GetSpaceIcon\")"] {
            assert_eq!(block_on(icons.take("space-1", Err(error.into()))), Verdict::Unanswered, "{error}");
        }
        assert_eq!(block_on(icons.take("space-1", Err("offline".into()))), Verdict::Unanswered);

        let Verdict::Icon(file) = block_on(icons.take("space-1", found("a1b2c3", "image/png", &png(1)))) else {
            panic!("an icon was sent");
        };
        assert_eq!(block_on(icons.take("space-1", Err("offline".into()))), Verdict::Icon(file.clone()));
        assert_eq!(
            block_on(icons.take("space-1", Err("unknown method: GetSpaceIcon".into()))),
            Verdict::Unanswered,
            "an older engine's fixed paths, even with one kept"
        );
        assert!(file.exists());
    }

    /// Bytes `ui.image` can't draw are no icon, and aren't remembered: the
    /// next ask is for the icon whole, never answered "unchanged".
    #[test]
    fn an_icon_that_cannot_be_drawn_is_none_and_asked_for_again() {
        let dir = tempfile::tempdir().unwrap();
        let icons = Icons::at(dir.path().to_owned());
        assert_eq!(block_on(icons.take("space-1", found("a1b2c3", "image/png", b"not a picture"))), Verdict::None);
        assert_eq!(asked(&icons, "space-1").get("known"), None);
        assert_eq!(files(dir.path()), Vec::<String>::new());

        // (A fingerprint that can't be part of a name: kept, under one that
        // matches none.)
        let Verdict::Icon(file) = block_on(icons.take("space-1", found("../a", "image/webp", &png(1)))) else {
            panic!("an icon was sent");
        };
        assert_eq!(file.parent(), Some(dir.path()));
        assert!(file.to_string_lossy().ends_with(".0.webp"), "{file:?}");
    }
}
