// SPDX-License-Identifier: GPL-3.0-only

//! The panel applet for the AppImage. COSMIC's panel finds applets by their
//! desktop entries, which a package installs and an AppImage cannot. So
//! when Postnova runs from an AppImage, it registers the applet it carries
//! in the user's own applications folder, started as `<AppImage> --applet`,
//! with the applet's icon beside it; and again whenever the AppImage has
//! moved. The applet is then added like any other, in Settings › Desktop ›
//! Panel › Applets.

use std::path::{Path, PathBuf};

/// The applet's desktop entry, as the package installs it.
const ENTRY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/target/xdgen/applet.desktop"
));
const ENTRY_NAME: &str = "io.github.satyakommula96.Postnova.Applet.desktop";
const ICON: &[u8] = include_bytes!(
    "../resources/icons/hicolor/symbolic/apps/io.github.satyakommula96.Postnova-symbolic.svg"
);
const ICON_NAME: &str = "io.github.satyakommula96.Postnova-symbolic.svg";

/// Registers the applet when Postnova runs from an AppImage.
pub fn register_applet() {
    let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from) else {
        return;
    };
    let Some(data) = dirs::data_dir() else {
        return;
    };
    // A package's applet is the one to keep.
    if installed_by_package() {
        return;
    }
    let Some(entry) = entry_for(&appimage) else {
        tracing::warn!(
            path = %appimage.display(),
            "not adding the panel applet: the AppImage's path cannot be written in a desktop entry"
        );
        return;
    };
    let result = write_if_changed(
        &data.join("applications").join(ENTRY_NAME),
        entry.as_bytes(),
    )
    .and_then(|_| {
        write_if_changed(
            &data.join("icons/hicolor/symbolic/apps").join(ICON_NAME),
            ICON,
        )
    });
    if let Err(e) = result {
        tracing::warn!("could not add the panel applet: {e}");
    }
}

/// Whether a package installed the applet in a system data folder.
fn installed_by_package() -> bool {
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.split(':')
        .any(|d| Path::new(d).join("applications").join(ENTRY_NAME).exists())
}

/// The applet's desktop entry, started from `appimage`; `None` for a path
/// a desktop entry cannot hold without escapes no launcher agrees on.
fn entry_for(appimage: &Path) -> Option<String> {
    let path = appimage.to_str()?;
    if path.contains(['"', '`', '$', '\\', '\n', '%']) {
        return None;
    }
    let exec = format!("Exec=\"{path}\" --applet");
    Some(
        ENTRY
            .lines()
            .map(|line| {
                if line.starts_with("Exec=") {
                    exec.as_str()
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
}

/// Writes `bytes` to `path` unless it already holds them.
fn write_if_changed(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|now| now == bytes) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_applet_starts_from_the_appimage() {
        let entry = entry_for(Path::new("/home/ada/Apps/Postnova 0.6.AppImage")).unwrap();
        assert!(entry.contains("\nExec=\"/home/ada/Apps/Postnova 0.6.AppImage\" --applet\n"));
        assert!(entry.contains("X-CosmicApplet=true"));
        // Without it the applet cannot bring Postnova to the front.
        assert!(entry.contains("X-HostWaylandDisplay=true"));
        assert_eq!(entry.matches("Exec=").count(), 1);
    }

    #[test]
    fn paths_a_desktop_entry_cannot_hold_are_refused() {
        assert!(entry_for(Path::new("/tmp/$HOME/Postnova.AppImage")).is_none());
        assert!(entry_for(Path::new("/tmp/50%/Postnova.AppImage")).is_none());
    }
}
