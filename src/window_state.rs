//! Keeps the remembered window size sane.
//!
//! eframe saves the window's geometry periodically and on exit, even while it is minimized, when
//! Windows reports a 0×0 client area at (-32000, -32000). Restored next time (clamped to 64×64),
//! that gave a tiny window. So bad geometry is replaced before it reaches the disk, and
//! any already saved by an earlier version is ignored at startup.

/// eframe's storage key for the window geometry.
pub const KEY: &str = "window";
pub const DEFAULT_SIZE: [f32; 2] = [1400.0, 900.0];
/// Smallest window, both when resizing and when restoring the last size.
pub const MIN_SIZE: [f32; 2] = [640.0, 480.0];

/// Far below the minimum: not a size the user chose, but a minimized window's.
fn too_small(width: f32, height: f32) -> bool {
    width < MIN_SIZE[0] / 2.0 || height < MIN_SIZE[1] / 2.0
}

/// Whether eframe's saved window state (RON) holds a usable size. Unknown formats count as
/// usable: eframe ignores what it can't read.
fn usable(state: &str) -> bool {
    let size = || {
        let (_, rest) = state.split_once("inner_size_points:(x:")?;
        let (w, rest) = rest.split_once(",y:")?;
        let (h, _) = rest.split_once(')')?;
        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
    };
    size().is_none_or(|(w, h)| !too_small(w, h))
}

/// What to store given the state eframe just saved and the last good one.
fn repaired(saved: &str, last_good: Option<&str>) -> Option<String> {
    if usable(saved) {
        return Some(saved.to_owned());
    }
    let good = last_good?;
    // Maximized or fullscreen with a bad normal size (eframe remembers the one it saw while
    // minimized): keep those flags and take only the normal geometry from the good state.
    const FLAGS: &str = ",fullscreen:";
    if let (Some((_, flags)), Some((geometry, _))) = (saved.split_once(FLAGS), good.split_once(FLAGS)) {
        if flags.contains("true") {
            return Some(format!("{geometry}{FLAGS}{flags}"));
        }
    }
    Some(good.to_owned())
}

/// The state saved by the previous session, if usable.
pub fn load(storage: Option<&dyn eframe::Storage>) -> Option<String> {
    storage?.get_string(KEY).filter(|s| usable(s))
}

/// Call from `App::save`, which runs right after eframe has stored the window state.
pub fn fix_saved(storage: &mut dyn eframe::Storage, last_good: &mut Option<String>) {
    let Some(saved) = storage.get_string(KEY) else { return };
    let state = repaired(&saved, last_good.as_deref());
    match &state {
        Some(state) if *state != saved => storage.set_string(KEY, state.clone()),
        Some(_) => {}
        None => storage.remove_string(KEY),
    }
    *last_good = state;
}

/// `NativeOptions::window_builder` hook: runs after eframe has applied the saved geometry.
pub fn fix_restored(builder: egui::ViewportBuilder) -> egui::ViewportBuilder {
    match builder.inner_size {
        Some(size) if too_small(size.x, size.y) => builder.with_inner_size(DEFAULT_SIZE),
        Some(size) => builder.with_inner_size(size.max(MIN_SIZE.into())),
        None => builder,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(size: &str, flags: &str) -> String {
        format!("(normal_geometry:(outer_position_pixels:Some((x:0.0,y:0.0)),scale_factor:1.25,inner_size_points:({size})),{flags})")
    }

    const NORMAL: &str = "fullscreen:false,maximized:false";
    const MAXIMIZED: &str = "fullscreen:false,maximized:true";

    #[test]
    fn minimized_geometry_is_never_kept() {
        let good = state("x:1200.0,y:800.0", NORMAL);
        let good_max = state("x:1200.0,y:800.0", MAXIMIZED);
        for size in ["x:0.0,y:0.0", "x:64.0,y:64.0"] {
            let bad = state(size, NORMAL);
            assert_eq!(repaired(&bad, None), None);
            assert_eq!(repaired(&bad, Some(&good)), Some(good.clone()));
            assert_eq!(repaired(&bad, Some(&good_max)), Some(good_max.clone()));
            assert_eq!(repaired(&state(size, MAXIMIZED), Some(&good)), Some(good_max.clone()));
        }
        assert_eq!(repaired(&good_max, Some(&good)), Some(good_max.clone()));
    }

    #[test]
    fn restored_window_is_never_below_the_minimum() {
        let restore = |size: [f32; 2]| fix_restored(egui::ViewportBuilder::default().with_inner_size(size)).inner_size;
        assert_eq!(restore([64.0, 64.0]), Some(DEFAULT_SIZE.into()));
        assert_eq!(restore([500.0, 900.0]), Some([640.0, 900.0].into()));
        assert_eq!(restore([640.0, 400.0]), Some(MIN_SIZE.into()));
        assert_eq!(restore([800.0, 600.0]), Some([800.0, 600.0].into()));
    }
}
