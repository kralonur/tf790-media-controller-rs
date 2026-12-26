//! Keeps the chosen brightness and clock timeout across restarts.
//!
//! This matters beyond convenience: at full brightness the backlight can draw more than a PC's USB
//! port supplies, and the unit then keeps resetting.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
};

use media_controller::app::{CLOCK_MINUTES, MIN_BRIGHTNESS_PERCENT};

pub struct SavedSettings {
    pub brightness: Option<SavedValue>,
    pub clock_minutes: Option<SavedValue>,
}

impl SavedSettings {
    pub fn load() -> Self {
        let path = |name| {
            std::env::var_os(name)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        };
        Self {
            brightness: path("TF790_BRIGHTNESS_FILE").map(SavedValue::brightness),
            clock_minutes: path("TF790_CLOCK_FILE").map(SavedValue::clock_minutes),
        }
    }
}

pub struct SavedValue {
    path: PathBuf,
    pub value: Option<u32>,
}

impl SavedValue {
    fn brightness(path: PathBuf) -> Self {
        Self::load(path, |percent| {
            (MIN_BRIGHTNESS_PERCENT..=100).contains(percent)
        })
    }

    fn clock_minutes(path: PathBuf) -> Self {
        Self::load(path, |minutes| CLOCK_MINUTES.contains(minutes))
    }

    fn load(path: PathBuf, valid: impl Fn(&u32) -> bool) -> Self {
        // Anything unreadable or out of range counts as "never chosen".
        let value = fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
            .filter(valid);
        Self { path, value }
    }

    /// Avoid rewriting an unchanged setting on the small flash partition.
    pub fn save(&mut self, value: u32) -> io::Result<()> {
        if self.value == Some(value) {
            return Ok(());
        }
        // The unit loses power without warning, so the old value stays until the new one is whole.
        let partial = self.path.with_extension("part");
        let mut file = File::create(&partial)?;
        writeln!(file, "{value}")?;
        file.sync_all()?;
        fs::rename(&partial, &self.path)?;
        self.value = Some(value);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_survives_a_restart_but_damage_does_not() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("tf790-brightness-{}", std::process::id()));
        let mut saved = SavedValue::brightness(path.clone());
        assert_eq!(saved.value, None);
        saved.save(35)?;
        assert_eq!(SavedValue::brightness(path.clone()).value, Some(35));

        // Saving the level that is already stored must not touch the flash again.
        fs::remove_file(&path)?;
        saved.save(35)?;
        assert!(!path.exists());

        for damaged in ["", "0", "101", "35 %"] {
            fs::write(&path, damaged)?;
            assert_eq!(SavedValue::brightness(path.clone()).value, None);
        }
        fs::remove_file(&path)
    }

    #[test]
    fn clock_remembers_off_and_only_valid_presets() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("tf790-clock-{}", std::process::id()));
        let mut saved = SavedValue::clock_minutes(path.clone());
        assert_eq!(saved.value, None);
        for minutes in CLOCK_MINUTES {
            saved.save(minutes)?;
            let loaded = SavedValue::clock_minutes(path.clone());
            assert_eq!(loaded.value, Some(minutes));
        }
        for damaged in ["", "-1", "3", "0.5", "30 min", "4294967295"] {
            fs::write(&path, damaged)?;
            assert_eq!(SavedValue::clock_minutes(path.clone()).value, None);
        }
        fs::remove_file(&path)
    }
}
