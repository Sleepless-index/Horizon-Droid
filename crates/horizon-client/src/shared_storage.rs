use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const PLAYER_FILES: &[&str] = &[
    "saves",
    "backups",
    "resourcepacks",
    "datapacks",
    "shaderpacks",
    "horizon-mods",
    "horizon-native-mods",
    "screenshots",
    "controls",
    "controlmap",
    "servers.dat",
    "horizon-mods.txt",
    "horizon-graphics.txt",
    "horizon-extras.txt",
    "horizon-controller.txt",
    "horizon-player.txt",
    "horizon.txt",
    "horizon-touch.json",
    "horizon-keypad.json",
    "options.txt",
];

const NO_MEDIA: &[&str] = &[
    "saves",
    "backups",
    "resourcepacks",
    "datapacks",
    "shaderpacks",
    "horizon-mods",
    "horizon-native-mods",
    "controls",
    "controlmap",
    "skins",
];

const MOVED: &str = "moved-to-shared";

static ACTIVE: OnceLock<PathBuf> = OnceLock::new();

pub fn active() -> Option<&'static Path> {
    ACTIVE.get().map(PathBuf::as_path)
}

pub fn folder_name(package: &str) -> &'static str {
    if package.ends_with(".dev") {
        "HorizonDev"
    } else if package.ends_with(".preview") {
        "HorizonPreview"
    } else {
        "Horizon"
    }
}

pub fn probe(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let file = dir.join(".horizon-probe");
    let ok = std::fs::write(&file, b"ok").is_ok();
    let _ = std::fs::remove_file(&file);
    ok
}

pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let copied = std::fs::copy(from, to)?;
    if copied != meta.len() || std::fs::metadata(to)?.len() != meta.len() {
        return Err(io::Error::other(format!(
            "short copy of {}",
            from.display()
        )));
    }
    Ok(())
}

fn free_name(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    (1..)
        .map(|n| dir.join(format!("{name}.{n}")))
        .find(|p| std::fs::symlink_metadata(p).is_err())
        .unwrap_or(first)
}

pub fn move_player_files(private: &Path, shared: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    for name in PLAYER_FILES {
        let src = private.join(name);
        if std::fs::symlink_metadata(&src).is_err() {
            continue;
        }
        let dst = shared.join(name);
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        if let Err(error) = copy_tree(&src, &dst) {
            let _ = if dst.is_dir() {
                std::fs::remove_dir_all(&dst)
            } else {
                std::fs::remove_file(&dst)
            };
            problems.push(format!("{name}: {error}"));
            continue;
        }
        let aside = private.join(MOVED);
        let renamed = std::fs::create_dir_all(&aside)
            .and_then(|()| std::fs::rename(&src, free_name(&aside, name)));
        if let Err(error) = renamed {
            problems.push(format!("{name}: copied, old copy kept: {error}"));
        }
    }
    problems
}

fn profile_dirs(root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(root.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect()
}

pub fn hide_from_gallery(dir: &Path) {
    for name in NO_MEDIA {
        let folder = dir.join(name);
        if folder.is_dir() {
            let _ = std::fs::write(folder.join(".nomedia"), b"");
        }
    }
    for profile in profile_dirs(dir) {
        hide_from_gallery(&profile);
    }
}

pub fn choose(private: &Path, shared: &Path) -> (PathBuf, Vec<String>) {
    if !probe(shared) {
        return (
            private.to_owned(),
            vec![format!("{} is not writable", shared.display())],
        );
    }
    let mut problems = move_player_files(private, shared);
    for profile in profile_dirs(private) {
        let Some(name) = profile.file_name() else {
            continue;
        };
        let target = shared.join("profiles").join(name);
        if std::fs::create_dir_all(&target).is_ok() {
            problems.extend(move_player_files(&profile, &target));
        }
    }
    hide_from_gallery(shared);
    (shared.to_owned(), problems)
}

pub fn activate(private: &Path, shared: &Path) -> Vec<String> {
    let (chosen, problems) = choose(private, shared);
    if chosen != private {
        let _ = ACTIVE.set(chosen);
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("horizon-shared-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn player_files_move_to_the_shared_folder_and_the_old_copy_is_set_aside() {
        let root = scratch("move");
        let (private, shared) = (root.join("private"), root.join("shared"));
        std::fs::create_dir_all(private.join("saves/World/region")).unwrap();
        std::fs::write(private.join("saves/World/level.dat"), b"level").unwrap();
        std::fs::write(
            private.join("saves/World/region/r.0.0.mca"),
            vec![7u8; 5000],
        )
        .unwrap();
        std::fs::write(private.join("options.txt"), b"fov:70\n").unwrap();
        std::fs::create_dir_all(private.join("sessions")).unwrap();
        std::fs::write(private.join("sessions/token.json"), b"secret").unwrap();

        let (chosen, problems) = choose(&private, &shared);

        assert_eq!(chosen, shared);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            std::fs::read(shared.join("saves/World/level.dat")).unwrap(),
            b"level"
        );
        assert_eq!(
            std::fs::read(shared.join("saves/World/region/r.0.0.mca"))
                .unwrap()
                .len(),
            5000
        );
        assert_eq!(
            std::fs::read(shared.join("options.txt")).unwrap(),
            b"fov:70\n"
        );
        assert!(!private.join("saves").exists());
        assert!(
            private
                .join("moved-to-shared/saves/World/level.dat")
                .is_file()
        );
        assert!(private.join("sessions/token.json").is_file());
        assert!(!shared.join("sessions").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn existing_shared_files_are_never_overwritten() {
        let root = scratch("keep");
        let (private, shared) = (root.join("private"), root.join("shared"));
        std::fs::create_dir_all(&private).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(private.join("options.txt"), b"old").unwrap();
        std::fs::write(shared.join("options.txt"), b"new").unwrap();

        choose(&private, &shared);

        assert_eq!(std::fs::read(shared.join("options.txt")).unwrap(), b"new");
        assert_eq!(std::fs::read(private.join("options.txt")).unwrap(), b"old");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn profiles_keep_their_own_folder_and_gallery_ignores_worlds_and_packs() {
        let root = scratch("profiles");
        let (private, shared) = (root.join("private"), root.join("shared"));
        std::fs::create_dir_all(private.join("profiles/profile-2/resourcepacks/P")).unwrap();
        std::fs::write(
            private.join("profiles/profile-2/resourcepacks/P/pack.mcmeta"),
            b"{}",
        )
        .unwrap();

        choose(&private, &shared);

        let moved = shared.join("profiles/profile-2");
        assert!(moved.join("resourcepacks/P/pack.mcmeta").is_file());
        assert!(moved.join("resourcepacks/.nomedia").is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unwritable_shared_folder_keeps_the_private_one() {
        let root = scratch("blocked");
        let blocker = root.join("file");
        std::fs::write(&blocker, b"x").unwrap();
        let private = root.join("private");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("options.txt"), b"keep").unwrap();

        let (chosen, problems) = choose(&private, &blocker.join("Horizon"));

        assert_eq!(chosen, private);
        assert!(!problems.is_empty());
        assert_eq!(std::fs::read(private.join("options.txt")).unwrap(), b"keep");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_folder_is_named_after_the_build() {
        assert_eq!(folder_name("dev.horizon.android"), "Horizon");
        assert_eq!(folder_name("dev.horizon.android.dev"), "HorizonDev");
    }
}
