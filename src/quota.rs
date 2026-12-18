//! Quota guard: parse `agy usage`, refuse jobs below a threshold, estimate and budget spend.

use crate::json::Value;
use std::process::{Command, Stdio};

pub const GEMINI_GROUP: &str = "Gemini Models";
pub const OTHER_GROUP: &str = "Claude and GPT models";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GroupUsage {
    pub name: String,
    pub weekly: Option<u32>,
    pub five_hour: Option<u32>,
    pub weekly_reset: String,
    pub five_hour_reset: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    pub groups: Vec<GroupUsage>,
}

impl Usage {
    pub fn group(&self, name: &str) -> Option<&GroupUsage> {
        self.groups.iter().find(|g| g.name == name)
    }

    pub fn to_value(&self) -> Value {
        Value::Arr(
            self.groups
                .iter()
                .map(|g| {
                    Value::obj()
                        .with("group", g.name.as_str())
                        .with("weekly_left_pct", g.weekly)
                        .with("five_hour_left_pct", g.five_hour)
                        .with("weekly_resets", g.weekly_reset.as_str())
                        .with("five_hour_resets", g.five_hour_reset.as_str())
                })
                .collect(),
        )
    }
}

/// Parse the tab- (or 2+ space-) separated table printed by `agy usage`.
pub fn parse_usage(text: &str) -> Usage {
    let mut usage = Usage::default();
    for raw in text.lines() {
        let line = strip_ansi(raw);
        let cols: Vec<&str> = if line.contains('\t') {
            line.split('\t').map(|c| c.trim()).filter(|c| !c.is_empty()).collect()
        } else {
            line.split("  ").map(|c| c.trim()).filter(|c| !c.is_empty()).collect()
        };
        if cols.len() < 3 {
            continue;
        }
        let which = match cols[1] {
            "Weekly Limit Remaining" => 0,
            "Five Hour Limit Remaining" => 1,
            _ => continue,
        };
        let Some(pct) = cols[2].strip_suffix('%').and_then(|n| n.trim().parse::<u32>().ok()) else {
            continue;
        };
        let reset = cols.get(3).copied().unwrap_or("").to_string();
        let name = cols[0].to_string();
        let idx = match usage.groups.iter().position(|g| g.name == name) {
            Some(i) => i,
            None => {
                usage.groups.push(GroupUsage { name, ..Default::default() });
                usage.groups.len() - 1
            }
        };
        let g = &mut usage.groups[idx];
        if which == 0 {
            g.weekly = Some(pct);
            g.weekly_reset = reset;
        } else {
            g.five_hour = Some(pct);
            g.five_hour_reset = reset;
        }
    }
    usage
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                while let Some(n) = chars.next() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// Run `agy usage` (stdout only; the spinner goes to stderr).
pub fn read_usage(agy_bin: &str) -> Result<Usage, String> {
    let out = crate::util::output_retry(Command::new(agy_bin).arg("usage").stdin(Stdio::null()).stderr(Stdio::null()))
        .map_err(|e| format!("cannot run `{} usage`: {}", agy_bin, e))?;
    let u = parse_usage(&String::from_utf8_lossy(&out.stdout));
    if u.groups.is_empty() {
        return Err("`agy usage` printed no quota table".into());
    }
    Ok(u)
}

pub fn group_for_model(model: &str) -> &'static str {
    if model.starts_with("gemini") {
        GEMINI_GROUP
    } else {
        OTHER_GROUP
    }
}

/// Valid model ids: lowercase letters, digits, dots and dashes. Short names get the gemini-4- prefix.
pub fn normalize_model(m: &str) -> Result<String, String> {
    let m = m.trim();
    if m.is_empty() || m.len() > 64 || !m.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.') {
        return Err(format!("invalid model id {:?}", m));
    }
    if m.starts_with("gemini") || m.starts_with("claude") || m.starts_with("gpt") {
        Ok(m.to_string())
    } else {
        Ok(format!("gemini-4-{}", m))
    }
}

#[derive(Debug, Clone)]
pub struct Guard {
    pub min_weekly: u32,
    pub min_five_hour: u32,
}

impl Default for Guard {
    fn default() -> Self {
        Guard { min_weekly: 15, min_five_hour: 10 }
    }
}

impl Guard {
    /// The thresholds the human configured (`AGY_BRIDGE_MIN_WEEKLY`, `AGY_BRIDGE_MIN_FIVE_HOUR`, whole percent 0-100).
    /// An empty value, or a plugin placeholder that was never filled in (starts with "$"), means "not set": the default.
    pub fn parse(weekly: Option<&str>, five_hour: Option<&str>) -> Result<Guard, String> {
        let one = |name: &str, v: Option<&str>, default: u32| -> Result<u32, String> {
            match v.map(|s| s.trim()).filter(|s| !s.is_empty() && !s.starts_with('$')) {
                None => Ok(default),
                Some(t) => t.parse::<u32>().ok().filter(|n| *n <= 100).ok_or_else(|| format!("{}: {:?} is not a whole number from 0 to 100", name, t)),
            }
        };
        let d = Guard::default();
        Ok(Guard { min_weekly: one("AGY_BRIDGE_MIN_WEEKLY", weekly, d.min_weekly)?, min_five_hour: one("AGY_BRIDGE_MIN_FIVE_HOUR", five_hour, d.min_five_hour)? })
    }

    pub fn from_env() -> Result<Guard, String> {
        Guard::parse(std::env::var("AGY_BRIDGE_MIN_WEEKLY").ok().as_deref(), std::env::var("AGY_BRIDGE_MIN_FIVE_HOUR").ok().as_deref())
    }

    /// "guard: no run starts when less than 15% of the weekly or 10% of the five-hour quota is left (set by the human)".
    pub fn line(&self) -> String {
        format!(
            "guard: no run starts when less than {}% of the weekly or {}% of the five-hour quota is left (set by the human; the caller cannot lower it)",
            self.min_weekly, self.min_five_hour
        )
    }
}

/// Fail when the quota of the model's group is below the thresholds or unreadable.
pub fn check_guard(usage: &Usage, model: &str, g: &Guard) -> Result<(), String> {
    let name = group_for_model(model);
    let Some(grp) = usage.group(name) else {
        return Err(format!("quota of group {:?} not found in `agy usage`: refusing to start", name));
    };
    match grp.weekly {
        None => return Err("weekly quota unreadable: refusing to start".into()),
        Some(w) if w < g.min_weekly => {
            return Err(format!("{} weekly quota left is {}% (< {}%, resets {}): refusing to start", name, w, g.min_weekly, grp.weekly_reset))
        }
        _ => {}
    }
    if let Some(f) = grp.five_hour {
        if f < g.min_five_hour {
            return Err(format!("{} five-hour quota left is {}% (< {}%, resets {}): refusing to start", name, f, g.min_five_hour, grp.five_hour_reset));
        }
    }
    Ok(())
}

/// Rough weekly-quota cost of ONE run in percent points. Measured: hydrogen-high on a 51 KB diff ~ 2 %.
/// Scaled by reasoning effort and input size; only used to refuse/ask before expensive jobs.
/// The account tier: how many points of the weekly quota one run (or council) may use. Set by the human
/// (`AGY_BRIDGE_PLAN` or `--plan`); Claude can only choose a lower number for a run, never a higher one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Plan {
    Starter,
    Pro,
    Max,
}

impl Plan {
    pub fn parse(s: &str) -> Result<Plan, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "starter" => Ok(Plan::Starter),
            "pro" => Ok(Plan::Pro),
            "max" => Ok(Plan::Max),
            other => Err(format!("unknown plan {:?}: use starter, pro or max", other)),
        }
    }
    /// Points of the weekly quota one run may use.
    pub fn budget_pct(self) -> f64 {
        match self {
            Plan::Starter => 50.0,
            Plan::Pro => 20.0,
            Plan::Max => 10.0,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Plan::Starter => "starter",
            Plan::Pro => "pro",
            Plan::Max => "max",
        }
    }
}

pub fn estimate_weekly_pct(model: &str, input_bytes: u64) -> f64 {
    let base = if model.ends_with("-xhigh") {
        4.0
    } else if model.ends_with("-high") {
        2.0
    } else if model.ends_with("-medium") {
        1.0
    } else if model.ends_with("-low") {
        0.5
    } else {
        2.0
    };
    let scale = (input_bytes as f64 / 51_200.0).max(1.0);
    base * scale
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "Gemini Models\tWeekly Limit Remaining\t35%\t2026-12-20T10:57:46Z\nGemini Models\tFive Hour Limit Remaining\t87%\t2026-12-16T11:58:35Z\nClaude and GPT models\tWeekly Limit Remaining\t100%\t\nClaude and GPT models\tFive Hour Limit Remaining\t100%\n";

    #[test]
    fn the_guard_thresholds_are_configurable_and_validated() {
        let g = Guard::parse(None, None).unwrap();
        assert_eq!((g.min_weekly, g.min_five_hour), (15, 10));
        let g = Guard::parse(Some("5"), Some("0")).unwrap();
        assert_eq!((g.min_weekly, g.min_five_hour), (5, 0));
        // an empty value or an unfilled plugin placeholder means "not set"
        let g = Guard::parse(Some(""), Some("${user_config.min_five_hour}")).unwrap();
        assert_eq!((g.min_weekly, g.min_five_hour), (15, 10));
        for bad in ["101", "-1", "abc", "1.5"] {
            assert!(Guard::parse(Some(bad), None).unwrap_err().contains("AGY_BRIDGE_MIN_WEEKLY"), "{}", bad);
        }
        assert!(Guard::parse(Some("5"), None).unwrap().line().contains("less than 5% of the weekly"));
    }

    #[test]
    fn parses_table() {
        let u = parse_usage(SAMPLE);
        let g = u.group(GEMINI_GROUP).unwrap();
        assert_eq!((g.weekly, g.five_hour), (Some(35), Some(87)));
        assert_eq!(g.weekly_reset, "2026-12-20T10:57:46Z");
        assert_eq!(u.group(OTHER_GROUP).unwrap().weekly, Some(100));
    }

    #[test]
    fn parses_space_separated_and_ansi() {
        let u = parse_usage("\x1b[2KGemini Models   Weekly Limit Remaining   9%   2026-12-20\n");
        assert_eq!(u.group(GEMINI_GROUP).unwrap().weekly, Some(9));
    }

    #[test]
    fn guard_thresholds() {
        let u = parse_usage(SAMPLE);
        assert!(check_guard(&u, "gemini-4-hydrogen-high", &Guard::default()).is_ok());
        assert!(check_guard(&u, "gemini-4-hydrogen-high", &Guard { min_weekly: 36, min_five_hour: 10 }).unwrap_err().contains("weekly"));
        assert!(check_guard(&u, "gemini-4-hydrogen-high", &Guard { min_weekly: 15, min_five_hour: 88 }).unwrap_err().contains("five-hour"));
        assert!(check_guard(&Usage::default(), "gemini-4-neon-high", &Guard::default()).is_err());
        // other group is judged on its own numbers
        assert!(check_guard(&u, "claude-opus-5-5-high", &Guard { min_weekly: 99, min_five_hour: 10 }).is_ok());
    }

    #[test]
    fn model_names() {
        assert_eq!(normalize_model("hydrogen-high").unwrap(), "gemini-4-hydrogen-high");
        assert_eq!(normalize_model("claude-opus-5-5-high").unwrap(), "claude-opus-5-5-high");
        assert!(normalize_model("a b").is_err());
        assert!(normalize_model("../x").is_err());
        assert!(normalize_model("").is_err());
        assert_eq!(group_for_model("gemini-4-neon-low"), GEMINI_GROUP);
        assert_eq!(group_for_model("claude-sonnet-5-5-low"), OTHER_GROUP);
    }

    #[test]
    fn plans_have_three_clear_limits() {
        assert_eq!(Plan::parse("Starter").unwrap().budget_pct(), 50.0);
        assert_eq!(Plan::parse(" pro ").unwrap().budget_pct(), 20.0);
        assert_eq!(Plan::parse("MAX").unwrap().budget_pct(), 10.0);
        assert!(Plan::parse("ultra").unwrap_err().contains("starter, pro or max"));
    }

    #[test]
    fn estimates() {
        assert_eq!(estimate_weekly_pct("gemini-4-hydrogen-high", 10_000), 2.0);
        assert_eq!(estimate_weekly_pct("gemini-4-hydrogen-xhigh", 102_400), 8.0);
        assert!(estimate_weekly_pct("gemini-4-neon-low", 0) < 1.0);
    }
}
