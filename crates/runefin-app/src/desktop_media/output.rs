//! PipeWire output monitoring via `pactl subscribe`.
//!
//! Watches the default sink and its active port. A transition away from
//! headphones while playback is active asks the app to pause.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

use super::{
    Controls, MediaControlEvent, OutputKind, Shared, classify_output, should_pause_on_output_change,
};

const QUERY_TIMEOUT: Duration = Duration::from_secs(2);

fn is_relevant_event(line: &str) -> bool {
    matches!(
        line.split_once(" on ")
            .and_then(|(_, rest)| rest.split_whitespace().next()),
        Some("sink" | "server")
    )
}

fn parse_active_port<'a>(list: &'a str, sink: &str) -> Option<&'a str> {
    let mut selected = false;
    for line in list.lines().map(str::trim) {
        if line.starts_with("Sink #") {
            selected = false;
        }
        if let Some(name) = line.strip_prefix("Name:") {
            selected = name.trim() == sink;
        }
        if selected && let Some(port) = line.strip_prefix("Active Port:") {
            let port = port.trim();
            return (!port.is_empty()).then_some(port);
        }
    }
    None
}

fn is_playing(state: &Shared) -> bool {
    state
        .read()
        .map(|snapshot| snapshot.status == "Playing")
        .unwrap_or(false)
}

async fn run_pactl(args: &[&str]) -> Option<String> {
    let output = timeout(QUERY_TIMEOUT, pactl().args(args).output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

async fn query_output() -> Option<OutputKind> {
    let sink = run_pactl(&["get-default-sink"]).await?;
    let sink = sink.trim();
    if sink.is_empty() {
        return None;
    }
    let list = run_pactl(&["list", "sinks"]).await?;
    let active_port = parse_active_port(&list, sink);
    Some(classify_output(sink, active_port))
}

fn pactl() -> Command {
    let mut command = Command::new("pactl");
    command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    command
}

pub(super) async fn watch(controls: Controls, state: Shared) {
    let Ok(mut child) = pactl().arg("subscribe").spawn() else {
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        return;
    };
    let mut lines = BufReader::new(stdout).lines();

    let mut previous = query_output().await;

    while let Ok(Some(line)) = lines.next_line().await {
        if !is_relevant_event(&line) {
            continue;
        }
        let Some(next) = query_output().await else {
            continue;
        };
        if previous.is_some_and(|prev| should_pause_on_output_change(prev, next))
            && is_playing(&state)
        {
            controls.send(MediaControlEvent::HeadphonesDisconnected);
        }
        previous = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_only_when_leaving_headphones() {
        use OutputKind::*;
        let sink = "alsa_output.pci-0000_00_1f.3.analog-stereo";
        let bluetooth = classify_output("bluez_output.AC_12_2F_00_00_01.1", None);
        let wired = classify_output(sink, Some("analog-output-headphones"));
        let speakers = classify_output(sink, Some("analog-output-speaker"));
        let other = classify_output(sink, None);
        assert_eq!(
            (bluetooth, wired, speakers, other),
            (Headphones, Headphones, Speakers, Other)
        );
        assert!(should_pause_on_output_change(bluetooth, other));
        assert!(should_pause_on_output_change(wired, speakers));
        assert!(!should_pause_on_output_change(speakers, wired));
        assert!(!should_pause_on_output_change(wired, bluetooth));
        for name in [
            "usb-Arctis_Headset",
            "AirPods_Pro",
            "buds_fit",
            "Headphones",
        ] {
            assert_eq!(classify_output(name, None), Headphones);
        }
        assert_eq!(classify_output(sink, Some("analog-HEADSET")), Headphones);
    }

    #[test]
    fn only_sink_and_server_events_trigger_a_query() {
        assert!(is_relevant_event("Event 'change' on sink #52"));
        assert!(is_relevant_event("Event 'change' on server #-1"));
        assert!(is_relevant_event("Event 'new' on sink #1\r"));
        assert!(!is_relevant_event("Event 'change' on sink-input #7"));
        assert!(!is_relevant_event("Event 'change' on source #3"));
        assert!(!is_relevant_event("Event 'remove' on client #9"));
        assert!(!is_relevant_event(""));
    }

    #[test]
    fn parses_active_port_of_the_matching_sink() {
        let list = "\
Sink #48
\tState: RUNNING
\tName: alsa_output.pci-0000_00_1f.3.analog-stereo
\tDescription: Built-in Audio
\tActive Port: analog-output-headphones
\tPorts:
\t\tanalog-output-headphones: Headphones (type: Headphones)
Sink #52
\tState: IDLE
\tName: bluez_output.AC_12_2F_00_00_01.1
\tDescription: AirPods
\tActive Port: 
";
        assert_eq!(
            parse_active_port(list, "alsa_output.pci-0000_00_1f.3.analog-stereo"),
            Some("analog-output-headphones")
        );
        assert_eq!(
            parse_active_port(list, "bluez_output.AC_12_2F_00_00_01.1"),
            None
        );
        assert_eq!(parse_active_port(list, "missing"), None);
        assert_eq!(parse_active_port("", "anything"), None);
    }
}
