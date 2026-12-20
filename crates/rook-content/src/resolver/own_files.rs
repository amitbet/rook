//! Rook's own files: `rbxasset://` paths Rook answers itself when no
//! install or package has them (the [`ProviderKind::Defaults`] provider
//! for files). Only what Rook may ship: today the Source Sans 3 fonts
//! (SIL Open Font License, `resources/fonts/SourceSans3-LICENSE.md`),
//! the open release of the family Roblox's default font, Source Sans Pro,
//! is, under Roblox's own family file name so text that asks for the
//! default (or any family that isn't there, which falls back to it)
//! draws with them.
//!
//! The font files come one of two ways: built in, with the `own-fonts`
//! feature (the desktop apps), or handed in at run time with
//! [`add_own_file`] (the web page fetches them beside its module rather
//! than growing it).
//!
//! [`ProviderKind::Defaults`]: super::ProviderKind::Defaults

use std::sync::{Arc, PoisonError, RwLock};

use rustc_hash::FxHashMap;

/// The family file text falls back to, and the faces it lists.
const FAMILY: &str = "fonts/families/SourceSansPro.json";
const FACES: &[(&str, u16, &str)] = &[
    ("fonts/rook/SourceSans3-Regular.otf", 400, "normal"),
    ("fonts/rook/SourceSans3-It.otf", 400, "italic"),
    ("fonts/rook/SourceSans3-Bold.otf", 700, "normal"),
];

/// The font files [`FACES`] lists, by file name, for an app to hand in
/// with [`add_own_file`] (`fonts/rook/` and the name).
pub const FONT_FILES: &[&str] = &[
    "SourceSans3-Regular.otf",
    "SourceSans3-It.otf",
    "SourceSans3-Bold.otf",
];

/// Where [`FONT_FILES`] go under `rbxasset://`.
pub const FONT_FOLDER: &str = "fonts/rook/";

static ADDED: RwLock<Option<FxHashMap<String, Arc<[u8]>>>> = RwLock::new(None);

/// Answer `path` (an `rbxasset://` path, without the scheme) with
/// `bytes` from now on, wherever no install or package has the file.
pub fn add_own_file(path: &str, bytes: Arc<[u8]>) {
    let mut added = ADDED.write().unwrap_or_else(PoisonError::into_inner);
    added
        .get_or_insert_with(FxHashMap::default)
        .insert(key(path), bytes);
}

fn key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

/// Rook's own file at `path`, if it has one.
pub(crate) fn own_file(path: &str) -> Option<Arc<[u8]>> {
    let k = key(path);
    if k == FAMILY.to_ascii_lowercase() {
        return has_fonts().then(|| family_json().into_bytes().into());
    }
    if let Some(bytes) = ADDED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|added| added.get(&k).cloned())
    {
        return Some(bytes);
    }
    built_in(&k)
}

/// Whether the regular face is there: without it the family file would
/// list faces that never load.
fn has_fonts() -> bool {
    let regular = FACES[0].0;
    ADDED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|added| added.contains_key(&key(regular)))
        || built_in(&key(regular)).is_some()
}

/// The family file, in the install's format.
fn family_json() -> String {
    let faces: Vec<String> = FACES
        .iter()
        .map(|(path, weight, style)| {
            format!(r#"{{"name":"{style} {weight}","weight":{weight},"style":"{style}","assetId":"rbxasset://{path}"}}"#)
        })
        .collect();
    format!(
        r#"{{"name":"Source Sans 3","faces":[{}]}}"#,
        faces.join(",")
    )
}

#[cfg(feature = "own-fonts")]
fn built_in(key: &str) -> Option<Arc<[u8]>> {
    const BUILT_IN: &[(&str, &[u8])] = &[
        (
            "fonts/rook/sourcesans3-regular.otf",
            include_bytes!("../../../../resources/fonts/SourceSans3-Regular.otf"),
        ),
        (
            "fonts/rook/sourcesans3-it.otf",
            include_bytes!("../../../../resources/fonts/SourceSans3-It.otf"),
        ),
        (
            "fonts/rook/sourcesans3-bold.otf",
            include_bytes!("../../../../resources/fonts/SourceSans3-Bold.otf"),
        ),
    ];
    BUILT_IN
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, bytes)| Arc::from(*bytes))
}

#[cfg(not(feature = "own-fonts"))]
fn built_in(_: &str) -> Option<Arc<[u8]>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_lists_the_faces_once_they_are_there() {
        let regular = "fonts/rook/SourceSans3-Regular.otf";
        add_own_file(regular, Arc::from(&b"font"[..]));
        let family = own_file("fonts/families/SourceSansPro.json").expect("listed");
        let json: serde_json::Value = serde_json::from_slice(&family).unwrap();
        let faces = json["faces"].as_array().unwrap();
        assert_eq!(faces.len(), FACES.len());
        assert_eq!(faces[0]["assetId"], format!("rbxasset://{regular}"));
        assert_eq!(faces[2]["weight"], 700);
        assert_eq!(own_file(regular).as_deref(), Some(&b"font"[..]));
        assert_eq!(own_file("fonts/rook/none.otf"), None);
    }
}
