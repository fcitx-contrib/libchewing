//! Migrate from older chewing versions.

use std::{
    env,
    fmt::Display,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
};

#[cfg(target_family = "unix")]
use std::os::unix::fs::OpenOptionsExt;

use log::info;
use scoped_error::{bail, expect_error, impl_context_error};

use crate::{dictionary::Trie, path::file_exists, zhuyin::Syllable};

/// Detects whether Windows data dir migration is needed.
pub fn should_migrate_windows_datadir() -> bool {
    if cfg!(not(target_os = "windows")) {
        return false;
    }
    let default_data_dir = env::home_dir().map(|path| path.join("Chewing"));
    if let Some(path) = default_data_dir
        && file_exists(&path)
        && path.is_dir()
    {
        return false;
    }
    if let Ok(path) = env::var("AppData") {
        let path = PathBuf::from(path).join("Chewing");
        if file_exists(&path) && path.is_dir() {
            return true;
        }
    }
    false
}

/// Migrates Windows data dir to %USERPROFILE%.
pub fn migrate_windows_datadir() -> Result<(), MigrateV4Error> {
    expect_error("Failed to migrate Windows data dir", || {
        if cfg!(not(target_os = "windows")) {
            bail!("Target OS was not Windows");
        }
        let Some(default_data_dir) = env::home_dir().map(|path| path.join("Chewing")) else {
            bail!("Failed to get USERPROFILE dir");
        };
        fs::create_dir_all(&default_data_dir)?;

        let Ok(path) = env::var("AppData") else {
            bail!("Failed to get APPDATA dir");
        };
        let path = PathBuf::from(path).join("Chewing");
        if !file_exists(&path) || !path.is_dir() {
            bail!("%APPDATA%/Chewing is not a valid directory");
        }
        fs::rename(&path, &default_data_dir)?;

        Ok(())
    })
}

/// Detects whether v4 migration is needed.
pub fn should_migrate_from_v3(base_path: &Path) -> bool {
    let chewing_dat_path = base_path.join("chewing.dat");
    let v4_path = base_path.join("v4");

    chewing_dat_path.exists() && !v4_path.exists()
}

/// Migrates v3 user dictionary format to v4 format.
pub fn migrate_v3_to_v4(base_path: &Path) -> Result<(), MigrateV4Error> {
    expect_error("Unable to migrate v3 user data to v4 format", || {
        let v4_path = base_path.join("v4");
        fs::create_dir_all(&v4_path)?;

        let chewing_dat_path = base_path.join("chewing.dat");
        let deleted_dat_path = base_path.join("chewing-deleted.dat");

        let chewing_dat = Trie::open(&chewing_dat_path)?;
        let deleted_dat = Trie::open(&deleted_dat_path)?;

        let user_dict_path = v4_path.join("user_dict.csv");

        info!("Migrate {} to v4 format", chewing_dat_path.display());

        let mut file_options = File::options();
        file_options.create(true).write(true);

        #[cfg(target_family = "unix")]
        {
            file_options.mode(0o600);
        }

        let mut user_dict = file_options.open(&user_dict_path)?;

        for (syllables, phrase) in chewing_dat.entries() {
            writeln!(
                user_dict,
                "{},{},{}",
                phrase,
                display_syllables(&syllables),
                0
            )?;
        }

        for (syllables, phrase) in deleted_dat.entries() {
            writeln!(
                user_dict,
                "{},{},-100",
                phrase,
                display_syllables(&syllables),
            )?;
        }

        user_dict.sync_all()?;

        Ok(())
    })
}

fn display_syllables(syllables: &[Syllable]) -> impl Display {
    syllables
        .iter()
        .map(|syl| syl.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

impl_context_error!(pub MigrateV4Error);
