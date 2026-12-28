//! Every setting as one line of JSON, for the desktop app: `settings --json` to a running server,
//! `snail-server settings --json` when none runs. Values are text in `server.conf` syntax, so what
//! a program reads here is what it may send back with `set <name> <value>`.

use crate::events::json_str;

use super::command::format_value;
use super::settings::{
    format_mbps, ApplyClass, ServerSettings, SettingKey, SettingRange, SettingsSnapshot,
};

/// `{"event":"settings","revision":N,"settings":[{"name":…,"value":…,"apply":…,…}]}`.
///
/// `apply` is `live`, `stream` (the video restarts for a moment) or `launch`. A setting has
/// either `options` or `min` and `max`.
pub fn settings_json(settings: &ServerSettings, revision: u32) -> String {
    let SettingsSnapshot { revision, entries } = settings.snapshot(revision);
    let items: Vec<String> = entries
        .iter()
        .map(|entry| {
            let apply = match entry.apply {
                ApplyClass::Live => "live",
                ApplyClass::RestartsStream => "stream",
                ApplyClass::NextLaunch => "launch",
            };
            let range = match entry.range {
                SettingRange::Bool => "\"options\":[\"off\",\"on\"]".to_owned(),
                SettingRange::U32 { min, max, .. } => {
                    let text = |value: u32| match entry.key {
                        SettingKey::BitrateKbps | SettingKey::DesktopBitrateKbps => {
                            format_mbps(value)
                        }
                        _ => value.to_string(),
                    };
                    format!(
                        "\"min\":{},\"max\":{}",
                        json_str(&text(min)),
                        json_str(&text(max))
                    )
                }
                SettingRange::Choice { options } => format!(
                    "\"options\":[{}]",
                    options
                        .iter()
                        .map(|name| json_str(name))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            };
            let value = match entry.key {
                SettingKey::BodyTracking if settings.estimated_set() == 0 => "off".to_owned(),
                _ => format_value(settings, entry.key),
            };
            format!(
                "{{\"name\":{},\"value\":{},\"apply\":\"{apply}\",{range}}}",
                json_str(entry.key.name()),
                json_str(&value),
            )
        })
        .collect();
    format!(
        "{{\"event\":\"settings\",\"revision\":{revision},\"settings\":[{}]}}",
        items.join(",")
    )
}

#[cfg(test)]
mod tests {
    use super::super::command::parse_value;
    use super::*;

    #[test]
    fn every_setting_is_there_and_its_value_can_be_sent_back() {
        let settings = ServerSettings::default();
        let line = settings_json(&settings, 4);
        assert!(
            line.starts_with("{\"event\":\"settings\",\"revision\":4,"),
            "{line}"
        );
        assert!(!line.contains('\n'));
        for key in SettingKey::ALL {
            let value = match key {
                SettingKey::BodyTracking if settings.estimated_set() == 0 => "off".to_owned(),
                _ => format_value(&settings, key),
            };
            assert!(
                line.contains(&format!(
                    "{{\"name\":\"{}\",\"value\":\"{value}\"",
                    key.name()
                )),
                "{} = {value}",
                key.name()
            );
            assert!(
                parse_value(key, &value).is_some(),
                "{} = {value}",
                key.name()
            );
        }
        assert!(
            line.contains(r#""name":"body_tracking","value":"off""#),
            "{line}"
        );
        assert!(
            line.contains(r#""name":"ssw_mode","value":"off","apply":"live","options":["off","auto","locked-half","adaptive"]"#),
            "{line}"
        );
        assert!(
            line.contains(r#""name":"ssw_reflex2","value":"off""#),
            "{line}"
        );
        assert!(
            line.contains(r#""name":"hand_tracking","value":"off""#),
            "{line}"
        );
        assert!(
            line.contains(r#""name":"refresh_hz","value":"90","apply":"stream","min":"#),
            "{line}"
        );
    }
}
