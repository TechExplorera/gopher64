//! Game library: scans a ROM folder, filters it by name and keeps favorites first.
//! The scanning/filtering logic is UI-agnostic so it can be unit tested; the Slint wiring
//! lives in `library_window`.

use crate::ui;
use slint::{ComponentHandle, Model};

/// Extensions recognized as N64 ROMs (compared case-insensitively).
pub const ROM_EXTENSIONS: [&str; 6] = ["n64", "v64", "z64", "7z", "zip", "bin"];
/// How many directory levels below the library folder are scanned.
pub const MAX_DEPTH: usize = 3;
/// Safety cap so a wrongly chosen folder (e.g. `/`) can't hang the UI.
pub const MAX_ENTRIES: usize = 5000;

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub ext: String,
    pub size: u64,
}

fn is_rom(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ROM_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Recursively collects ROM files under `dir` (up to `max_depth` levels), sorted by name.
pub fn scan(dir: &std::path::Path, max_depth: usize) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(read_dir) = std::fs::read_dir(&current) else {
            continue;
        };
        for item in read_dir.flatten() {
            let path = item.path();
            let Ok(file_type) = item.file_type() else {
                continue;
            };
            if item.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if file_type.is_dir() {
                if depth < max_depth {
                    stack.push((path, depth + 1));
                }
            } else if is_rom(&path) {
                let (Some(stem), Some(ext), Some(path_str)) = (
                    path.file_stem().and_then(|s| s.to_str()),
                    path.extension().and_then(|s| s.to_str()),
                    path.to_str(),
                ) else {
                    continue; // non UTF-8 paths can't be passed to the emulator
                };
                out.push(Entry {
                    path: path_str.to_string(),
                    name: stem.to_string(),
                    ext: ext.to_uppercase(),
                    size: item.metadata().map(|m| m.len()).unwrap_or(0),
                });
                if out.len() >= MAX_ENTRIES {
                    stack.clear();
                    break;
                }
            }
        }
    }
    out.sort_by_cached_key(|e| e.name.to_lowercase());
    out
}

/// Human readable size, e.g. "8.0 MB".
pub fn format_size(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// Entries whose name contains every word of `query` (case-insensitive), favorites first.
pub fn filter<'a>(entries: &'a [Entry], query: &str, favorites: &[String]) -> Vec<&'a Entry> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    let mut result: Vec<&Entry> = entries
        .iter()
        .filter(|e| {
            let name = e.name.to_lowercase();
            words.iter().all(|w| name.contains(w.as_str()))
        })
        .collect();
    // stable sort keeps the alphabetical order inside each group
    result.sort_by_key(|e| !favorites.contains(&e.path));
    result
}

type Shared = std::sync::Arc<std::sync::Mutex<Vec<Entry>>>;

fn publish(app: &ui::gui::AppWindow, entries: &[Entry]) {
    let config = ui::config::Config::load(); // read-only: never written back
    let favorites = &config.ui.favorites;
    let query = app.get_library_query();
    let rows: Vec<ui::gui::LibraryEntry> = filter(entries, &query, favorites)
        .into_iter()
        .map(|e| ui::gui::LibraryEntry {
            path: e.path.as_str().into(),
            name: e.name.as_str().into(),
            details: format!("{} · {}", e.ext, format_size(e.size)).into(),
            favorite: favorites.contains(&e.path),
        })
        .collect();
    app.set_library_total(entries.len() as i32);
    app.set_library_games(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(rows),
    )));
}

fn rescan(weak: slint::Weak<ui::gui::AppWindow>, shared: Shared, dir: String) {
    if dir.is_empty() {
        return;
    }
    weak.upgrade_in_event_loop(|h| h.set_library_scanning(true))
        .unwrap();
    tokio::task::spawn_blocking(move || {
        let entries = scan(std::path::Path::new(&dir), MAX_DEPTH);
        *shared.lock().unwrap() = entries.clone();
        weak.upgrade_in_event_loop(move |h| {
            publish(&h, &entries);
            h.set_library_scanning(false);
        })
        .unwrap();
    });
}

pub fn library_window(app: &ui::gui::AppWindow, config: &ui::config::Config) {
    let shared: Shared = Default::default();
    let dir = config.ui.library_dir.to_string_lossy().to_string();
    app.set_library_dir(dir.as_str().into());
    rescan(app.as_weak(), shared.clone(), dir);

    let (weak, s) = (app.as_weak(), shared.clone());
    app.on_library_refresh(move || {
        let h = weak.unwrap();
        rescan(weak.clone(), s.clone(), h.get_library_dir().to_string());
    });

    let (weak, s) = (app.as_weak(), shared.clone());
    app.on_library_query_changed(move || {
        publish(&weak.unwrap(), &s.lock().unwrap());
    });

    let weak = app.as_weak();
    app.on_library_toggle_favorite(move |path| {
        {
            let mut config = ui::config::Config::new(); // written back on drop
            let favs = &mut config.ui.favorites;
            if let Some(pos) = favs.iter().position(|p| p == path.as_str()) {
                favs.remove(pos);
            } else {
                favs.push(path.to_string());
            }
        }
        // only the star changes: update rows in place, keep order until the next search
        let games = weak.unwrap().get_library_games();
        for i in 0..games.row_count() {
            if let Some(mut row) = games.row_data(i)
                && row.path == path
            {
                row.favorite = !row.favorite;
                games.set_row_data(i, row);
            }
        }
    });

    #[cfg(not(target_os = "android"))]
    {
        let (weak, s) = (app.as_weak(), shared);
        app.on_library_choose_dir(move || {
            let weak = weak.clone();
            let s = s.clone();
            let start = weak.unwrap().get_library_dir().to_string();
            tokio::spawn(async move {
                let mut dialog = rfd::AsyncFileDialog::new().set_title("ROM folder");
                if !start.is_empty() && std::fs::exists(&start).unwrap_or(false) {
                    dialog = dialog.set_directory(&start);
                }
                if let Some(folder) = dialog.pick_folder().await
                    && let Some(dir) = folder.path().to_str().map(str::to_string)
                {
                    let d = dir.clone();
                    weak.upgrade_in_event_loop(move |h| h.set_library_dir(d.into()))
                        .unwrap();
                    rescan(weak, s, dir);
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> Entry {
        Entry {
            path: format!("/roms/{name}.z64"),
            name: name.to_string(),
            ext: "Z64".to_string(),
            size: 0,
        }
    }

    #[test]
    fn scan_finds_roms_recursively_and_sorted() {
        let root = std::env::temp_dir().join(format!("g64-lib-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        std::fs::write(root.join("Zelda.z64"), [0u8; 10]).unwrap();
        std::fs::write(root.join("a/mario.V64"), [0u8; 10]).unwrap();
        std::fs::write(root.join("a/b/kart.zip"), [0u8; 10]).unwrap();
        std::fs::write(root.join("a/readme.txt"), b"x").unwrap();
        std::fs::write(root.join(".hidden/secret.z64"), b"x").unwrap();

        let names: Vec<String> = scan(&root, MAX_DEPTH).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["kart", "mario", "Zelda"]);
        // depth 0 only sees the top-level file
        assert_eq!(scan(&root, 0).len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn filter_matches_all_words_and_puts_favorites_first() {
        let entries = vec![
            entry("Mario Kart 64"),
            entry("Super Mario 64"),
            entry("Zelda"),
        ];
        let favs = vec!["/roms/Super Mario 64.z64".to_string()];
        let names = |v: Vec<&Entry>| v.into_iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(filter(&entries, "", &favs)),
            ["Super Mario 64", "Mario Kart 64", "Zelda"]
        );
        assert_eq!(
            names(filter(&entries, "mario 64", &[])),
            ["Mario Kart 64", "Super Mario 64"]
        );
        assert_eq!(names(filter(&entries, "KART", &[])), ["Mario Kart 64"]);
        assert!(filter(&entries, "metroid", &[]).is_empty());
    }

    #[test]
    fn size_is_human_readable() {
        assert_eq!(format_size(8 * 1024 * 1024), "8.0 MB");
        assert_eq!(format_size(1500), "2 KB");
    }
}
