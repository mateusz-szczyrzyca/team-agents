//! Bounded configuration for the supervisors' room.
use serde::Deserialize;

/// A key in the `[supervision]` section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "snake_case")]
pub enum SupervisionKey {
    /// Minutes a supervisor takes for one turn.
    TurnMinutes,
    /// Posts a supervisor makes in an hour.
    PostsPerHour,
    /// Entries kept in the room.
    RoomKeep,
}

/// A supervision configuration value lies outside its permitted range.
#[derive(Debug, thiserror::Error)]
#[error("invalid [supervision] {key} value {value}")]
pub struct InvalidSupervision {
    /// The key whose bounds were violated.
    pub key: SupervisionKey,
    /// The rejected number.
    pub value: i64,
    /// A numeric conversion failure, when the number cannot fit in u16.
    #[source]
    source: Option<std::num::TryFromIntError>,
}

/// Validated `[supervision]` bounds; absent sections keep the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisionSettings {
    /// Minutes per supervisor turn, 1 through 60.
    turn_minutes: u16,
    /// Posts per supervisor hour, 1 through 60.
    posts_per_hour: u16,
    /// Room entries kept, 20 through 2000.
    room_keep: u16,
}
impl Default for SupervisionSettings {
    fn default() -> Self {
        Self {
            turn_minutes: 10,
            posts_per_hour: 6,
            room_keep: 200,
        }
    }
}
impl SupervisionSettings {
    /// The minutes of one supervisor turn.
    #[must_use]
    pub const fn turn_minutes(self) -> u16 {
        self.turn_minutes
    }
    /// The posts a supervisor makes in an hour.
    #[must_use]
    pub const fn posts_per_hour(self) -> u16 {
        self.posts_per_hour
    }
    /// The number of room entries kept.
    #[must_use]
    pub const fn room_keep(self) -> u16 {
        self.room_keep
    }
}

/// Unchecked TOML numbers; validation precedes construction of [`SupervisionSettings`].
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct RawSupervision {
    /// The unchecked turn length.
    turn_minutes: i64,
    /// The unchecked post rate.
    posts_per_hour: i64,
    /// The unchecked room size.
    room_keep: i64,
}
impl Default for RawSupervision {
    fn default() -> Self {
        let defaults = SupervisionSettings::default();
        Self {
            turn_minutes: i64::from(defaults.turn_minutes),
            posts_per_hour: i64::from(defaults.posts_per_hour),
            room_keep: i64::from(defaults.room_keep),
        }
    }
}
impl RawSupervision {
    /// Checks all bounds before making settings available to decisions.
    ///
    /// # Errors
    /// Returns [`InvalidSupervision`] naming the first key outside its inclusive bounds.
    pub(super) fn validate(self) -> Result<SupervisionSettings, InvalidSupervision> {
        Ok(SupervisionSettings {
            turn_minutes: bounded(SupervisionKey::TurnMinutes, self.turn_minutes, 1..=60)?,
            posts_per_hour: bounded(SupervisionKey::PostsPerHour, self.posts_per_hour, 1..=60)?,
            room_keep: bounded(SupervisionKey::RoomKeep, self.room_keep, 20..=2000)?,
        })
    }
}

/// Converts only numbers in the key's inclusive range, retaining conversion failures.
fn bounded(key: SupervisionKey, value: i64, range: std::ops::RangeInclusive<u16>) -> Result<u16, InvalidSupervision> {
    let number = u16::try_from(value).map_err(|source| InvalidSupervision {
        key,
        value,
        source: Some(source),
    })?;
    if !range.contains(&number) {
        return Err(InvalidSupervision {
            key,
            value,
            source: None,
        });
    }
    Ok(number)
}

#[cfg(test)]
mod tests;
