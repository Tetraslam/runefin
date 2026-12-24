//! Resolve a remote-control target against a single fresh session list.
use crate::RemoteSession;

#[derive(Debug, PartialEq, Eq)]
pub enum TargetError {
    NotFound,
    NotControllable(Vec<String>),
    Ambiguous(Vec<String>),
}

/// Stop at the first matching tier even if every match there is offline.
/// Never retarget a command using playback activity or the order of the list.
pub fn resolve<'a>(
    sessions: &'a [RemoteSession],
    target: &str,
) -> Result<&'a RemoteSession, TargetError> {
    let target = target.trim().to_lowercase();
    if target.is_empty() {
        return Err(TargetError::NotFound);
    }
    let rank = |s: &RemoteSession| {
        if s.id.to_lowercase() == target {
            return Some(0);
        }
        let device = s.device_name.to_lowercase();
        if device == target {
            return Some(1);
        }
        let user = s.user_name.to_lowercase();
        if user == target {
            return Some(2);
        }
        let haystack = format!("{user} {device} {}", s.client.to_lowercase());
        target
            .split_whitespace()
            .all(|word| haystack.contains(word))
            .then_some(3)
    };
    let mut tier = u8::MAX;
    let mut matches = Vec::new();
    for session in sessions {
        let Some(priority) = rank(session) else {
            continue;
        };
        if priority < tier {
            tier = priority;
            matches.clear();
        }
        if priority == tier {
            matches.push(session);
        }
    }
    if matches.is_empty() {
        return Err(TargetError::NotFound);
    }
    let mut viable = matches
        .iter()
        .copied()
        .filter(|s| s.supports_remote_control && !s.id.is_empty());
    let Some(first) = viable.next() else {
        return Err(TargetError::NotControllable(
            matches.iter().map(|s| s.id.clone()).collect(),
        ));
    };
    if let Some(second) = viable.next() {
        let ids = [first, second]
            .into_iter()
            .chain(viable)
            .map(|s| s.id.clone())
            .collect();
        return Err(TargetError::Ambiguous(ids));
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_match_never_falls_through_or_breaks_a_tie() {
        let make = |id: &str, name: &str, active| RemoteSession {
            id: id.into(),
            device_name: name.into(),
            user_name: "Sam".into(),
            supports_remote_control: active,
            ..Default::default()
        };
        let sessions = [
            make("a", "TV", false),
            make("b", "Office TV", true),
            make("c", "Office TV", true),
        ];
        assert_eq!(resolve(&sessions, "  ").unwrap_err(), TargetError::NotFound);
        assert_eq!(
            resolve(&sessions, " tv ").unwrap_err(),
            TargetError::NotControllable(vec!["a".into()])
        );
        assert_eq!(
            resolve(&sessions, "office sam").unwrap_err(),
            TargetError::Ambiguous(vec!["b".into(), "c".into()])
        );
        assert_eq!(resolve(&sessions, "B").unwrap().id, "b");
    }
}
