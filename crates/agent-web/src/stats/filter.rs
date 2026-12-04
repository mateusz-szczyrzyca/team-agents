//! Validated GET filters shared by the controls and daily aggregation.
use super::{Error, ROLES};
use crate::html::Html;
use agent_core::kinds::{CliKind, Role};

/// The four supported CLI filters, in menu order.
const CLIS: [CliKind; 4] = [CliKind::Claude, CliKind::Codex, CliKind::Gemini, CliKind::Opencode];
/// Validated range and optional dimensions; absence means all values.
#[derive(Debug)]
pub(super) struct Filters {
    /// Number of local days, including today; `None` includes all history.
    pub(super) days: Option<u16>,
    /// Role to include, or every role.
    pub(super) role: Option<Role>,
    /// CLI to include, or every CLI.
    pub(super) cli: Option<CliKind>,
}
impl Filters {
    /// Parses finite choices before history is read.
    pub(super) fn parse(query: &str) -> Result<Self, Error> {
        if query.len() > 4096 {
            return Err(Error::QueryLength);
        }
        let fields = crate::answers::fields(query.as_bytes()).map_err(Error::Form)?;
        let mut result = Self {
            days: Some(14),
            role: None,
            cli: None,
        };
        for (key, value) in fields {
            match key.as_str() {
                "days" => {
                    result.days = match value.as_str() {
                        "7" => Some(7),
                        "14" => Some(14),
                        "30" => Some(30),
                        "all" => None,
                        _ => return Err(Error::Filter("days", "7, 14, 30, all")),
                    }
                }
                "role" => {
                    result.role = choice(
                        &value,
                        &ROLES,
                        "role",
                        "all, coordinator, member, solo, reviewer, worker, investigator",
                    )?;
                }
                "cli" => {
                    result.cli = choice(&value, &CLIS, "cli", "all, claude, codex, gemini, opencode")?;
                }
                _ => return Err(Error::Filter("field", "days, role, cli")),
            }
        }
        Ok(result)
    }
    /// Renders a plain GET form whose selected values survive submission.
    pub(super) fn form(&self, h: &mut Html) {
        h.raw("<form class=\"stats-filters\" method=\"get\" action=\"/stats\"><label>Days <select name=\"days\">");
        let days = self.days.map_or_else(|| "all".to_owned(), |d| d.to_string());
        for value in ["7", "14", "30", "all"] {
            option(h, value, &days);
        }
        h.raw("</select></label><label>Role <select name=\"role\">");
        let role = self.role.map_or_else(|| "all".to_owned(), |r| r.to_string());
        option(h, "all", &role);
        for value in ROLES {
            option(h, &value.to_string(), &role);
        }
        h.raw("</select></label><label>CLI <select name=\"cli\">");
        let cli = self.cli.map_or_else(|| "all".to_owned(), |c| c.to_string());
        option(h, "all", &cli);
        for value in CLIS {
            option(h, &value.to_string(), &cli);
        }
        h.raw("</select></label><button type=\"submit\">Apply</button></form>");
    }
}
/// Converts the explicit all choice or a member of the finite domain.
fn choice<T: Copy + ToString>(
    value: &str,
    values: &[T],
    name: &'static str,
    allowed: &'static str,
) -> Result<Option<T>, Error> {
    if value == "all" {
        return Ok(None);
    }
    values
        .iter()
        .copied()
        .find(|candidate| candidate.to_string() == value)
        .map(Some)
        .ok_or(Error::Filter(name, allowed))
}
/// Escaped option with its current value selected.
fn option(h: &mut Html, value: &str, selected: &str) {
    h.raw("<option value=\"").attr(value).raw("\"");
    if value == selected {
        h.raw(" selected");
    }
    h.raw(">").text(value).raw("</option>");
}
