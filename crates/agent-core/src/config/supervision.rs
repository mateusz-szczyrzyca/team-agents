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
    /// Minutes a supervisor may object to a proposal.
    ObjectionMinutes,
    /// Hours before the lead role rotates to the next supervisor.
    LeadHours,
}

/// How the supervisors agree before a change runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display, serde::Serialize, serde::Deserialize)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Agreement {
    /// The lead decides, after the objection window has passed.
    Lead,
    /// The supervisors agree, or the human decides when they do not.
    ConsensusOrHuman,
    /// The majority of the supervisors agrees.
    Majority,
}

/// Why an `[supervision] agreement` text is not a valid [`Agreement`].
#[derive(Debug, thiserror::Error)]
#[error("invalid [supervision] agreement {text:?}; expected lead, consensus_or_human or majority")]
pub struct InvalidAgreement {
    /// The rejected text.
    pub text: String,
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
    /// Rule used to agree on a supervisor's proposed change.
    agreement: Agreement,
    /// Voting window in minutes, 1 through 240.
    objection_minutes: u16,
    /// Lead rotation interval in hours, 1 through 168.
    lead_hours: u16,
}
impl Default for SupervisionSettings {
    fn default() -> Self {
        Self {
            turn_minutes: 10,
            posts_per_hour: 6,
            room_keep: 200,
            agreement: Agreement::Lead,
            objection_minutes: 15,
            lead_hours: 24,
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
    /// The kind of agreement the supervisors reach before a change runs.
    #[must_use]
    pub const fn agreement(self) -> Agreement {
        self.agreement
    }
    /// The minutes a supervisor may object to a proposal, 1 through 240.
    #[must_use]
    pub const fn objection_minutes(self) -> u16 {
        self.objection_minutes
    }
    /// Hours before the lead role rotates in table order, 1 through 168; used only by [`Agreement::Lead`].
    #[must_use]
    pub const fn lead_hours(self) -> u16 {
        self.lead_hours
    }
}

impl std::str::FromStr for Agreement {
    type Err = InvalidAgreement;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "lead" => Ok(Self::Lead),
            "consensus_or_human" => Ok(Self::ConsensusOrHuman),
            "majority" => Ok(Self::Majority),
            _ => Err(InvalidAgreement { text: text.to_owned() }),
        }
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
    /// The unchecked agreement text.
    agreement: Option<String>,
    /// The unchecked objection window.
    objection_minutes: i64,
    /// The unchecked lead rotation interval.
    lead_hours: i64,
}
impl Default for RawSupervision {
    fn default() -> Self {
        let defaults = SupervisionSettings::default();
        Self {
            turn_minutes: i64::from(defaults.turn_minutes),
            posts_per_hour: i64::from(defaults.posts_per_hour),
            room_keep: i64::from(defaults.room_keep),
            agreement: None,
            objection_minutes: i64::from(defaults.objection_minutes),
            lead_hours: i64::from(defaults.lead_hours),
        }
    }
}
impl RawSupervision {
    /// Checks all bounds before making settings available to decisions.
    ///
    /// # Errors
    /// Returns [`super::ConfigError::Supervision`] for a number outside its inclusive bounds,
    /// or [`super::ConfigError::SupervisionAgreement`] for an unknown agreement rule.
    pub(super) fn validate(self) -> Result<SupervisionSettings, super::ConfigError> {
        Ok(SupervisionSettings {
            turn_minutes: bounded(SupervisionKey::TurnMinutes, self.turn_minutes, 1..=60)?,
            posts_per_hour: bounded(SupervisionKey::PostsPerHour, self.posts_per_hour, 1..=60)?,
            room_keep: bounded(SupervisionKey::RoomKeep, self.room_keep, 20..=2000)?,
            agreement: match self.agreement {
                Some(text) => text.parse()?,
                None => SupervisionSettings::default().agreement,
            },
            objection_minutes: bounded(SupervisionKey::ObjectionMinutes, self.objection_minutes, 1..=240)?,
            lead_hours: bounded(SupervisionKey::LeadHours, self.lead_hours, 1..=168)?,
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
