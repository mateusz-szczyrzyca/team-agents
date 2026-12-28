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
    #[expect(
        clippy::unused_self,
        clippy::unnecessary_wraps,
        reason = "the stub of the RED step reads no value and refuses nothing; the GREEN step bounds them"
    )]
    pub(super) fn validate(self) -> Result<SupervisionSettings, InvalidSupervision> {
        Ok(SupervisionSettings::default())
    }
}

#[cfg(test)]
mod tests;
