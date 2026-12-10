use super::*;

/// Stable names survive insertion of new steps. Bump the version only for a new required answer.
const VERSION: u32 = 1;
const STEPS: [(&str, u32); 6] = [
    ("welcome", 0),
    ("permissions", 1),
    ("language", 1),
    ("cuts", 1),
    ("services", 0),
    ("ready", 0),
];

pub(super) fn canonical_step(patch: &mut Value) -> Result<()> {
    if let Some(value) = patch.pointer("/onboarding/lastStep") {
        let step = value
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| STEPS.get(i))
            .ok_or_else(|| invalid("onboarding/lastStep"))?;
        patch["onboarding"]["stepId"] = json!(step.0);
    }
    Ok(())
}
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct SetupEntry {
    pub open: bool,
    pub banner: bool,
    pub upgrade: bool,
    pub step: u32,
    pub steps: Vec<u32>,
    pub version: u32,
}
fn entry(flow: &Value) -> SetupEntry {
    let completed = flow["completedAt"].is_string();
    let dismissed = flow["dismissedAt"].is_string();
    let version = flow["version"].as_u64().unwrap_or(0).min(u32::MAX.into()) as u32;
    let upgrade = completed && version < VERSION;
    let steps: Vec<_> = STEPS
        .iter()
        .enumerate()
        .filter(|(_, (name, since))| !upgrade || *since > version || *name == "ready")
        .map(|(i, _)| i as u32 + 1)
        .collect();
    let position = flow["stepId"]
        .as_str()
        .and_then(|name| STEPS.iter().position(|(k, _)| *k == name))
        .map(|i| i as u32 + 1)
        .unwrap_or(flow["lastStep"].as_u64().unwrap_or(1) as u32);
    let step = if upgrade
        && (flow["upgradingTo"].as_u64() != Some(VERSION.into()) || !steps.contains(&position))
    {
        steps[0]
    } else {
        position
    };
    SetupEntry {
        open: (!completed || upgrade) && !dismissed,
        banner: (!completed || upgrade) && dismissed && flow["bannerHidden"] != true,
        upgrade,
        step,
        steps,
        version: VERSION,
    }
}
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn setup_entry(directory: String, preferred_language: String) -> Result<SetupEntry> {
    let (store, _lock) = Store::open(directory, preferred_language)?;
    Ok(entry(&store.load()?.0["onboarding"]))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quit_dismiss_completion_and_version_upgrade_are_distinct() {
        let mut flow = defaults("en")["onboarding"].clone();
        assert!(entry(&flow).open);
        flow["lastStep"] = 3.into();
        assert_eq!(entry(&flow).step, 3);
        flow["stepId"] = "cuts".into();
        assert_eq!(entry(&flow).step, 4);
        flow["dismissedAt"] = "2026-11-21T00:00:00Z".into();
        assert!(entry(&flow).banner);
        assert!(!entry(&flow).open);
        flow["bannerHidden"] = true.into();
        assert!(!entry(&flow).banner);
        flow["completedAt"] = flow["dismissedAt"].clone();
        flow["dismissedAt"] = Value::Null;
        let upgrade = entry(&flow);
        assert_eq!(upgrade.steps, vec![2, 3, 4, 6]);
        assert_eq!(upgrade.step, 2);
        flow["version"] = 1.into();
        assert!(!entry(&flow).open);
        assert!(!entry(&flow).banner);
    }
}
