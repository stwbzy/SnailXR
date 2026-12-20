//! What the desktop says over D-Bus: whether it is dark, whether it wants less motion and, in
//! Plasma, how much of a monitor its bars leave free. Any of it may be missing.

use std::time::Duration;

use zbus::blocking::{connection, Connection, Proxy};
use zbus::zvariant::{OwnedValue, Value};

/// Nobody waits longer than this for the desktop.
const PATIENCE: Duration = Duration::from_millis(400);
const APPEARANCE: &str = "org.freedesktop.appearance";

/// What the user chose for the whole desktop.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Taste {
    /// `None`: it does not say.
    pub dark: Option<bool>,
    /// Less motion.
    pub calm: bool,
}

/// A connection to the desktop, if there is one.
pub struct Desktop(Option<Connection>);

impl Desktop {
    /// Connects to the session bus.
    pub fn connect() -> Self {
        let bus = connection::Builder::session()
            .and_then(|builder| builder.method_timeout(PATIENCE).build());
        Self(bus.ok())
    }

    fn settings(&self) -> Option<Proxy<'static>> {
        Proxy::new(
            self.0.as_ref()?,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
        )
        .ok()
    }

    /// How the user likes the desktop now.
    pub fn taste(&self) -> Taste {
        let portal = self.settings();
        let read = |key: &str| {
            let portal = portal.as_ref()?;
            let value: OwnedValue = portal
                .call("ReadOne", &(APPEARANCE, key))
                // Portals from before 2023.
                .or_else(|_| portal.call("Read", &(APPEARANCE, key)))
                .ok()?;
            number(&value)
        };
        Taste {
            dark: read("color-scheme").map(|scheme| scheme == 1),
            calm: read("reduced-motion") == Some(1) || no_animations(),
        }
    }

    /// Calls `changed` from another thread each time the user changes the look of the desktop.
    pub fn watch(&self, changed: impl Fn(bool) + Send + 'static) {
        let Some(portal) = self.settings() else {
            return;
        };
        let watch = move || {
            let Ok(signals) = portal.receive_signal("SettingChanged") else {
                return;
            };
            for signal in signals {
                let body = signal.body();
                let Ok((space, key, value)) = body.deserialize::<(String, String, Value<'_>)>()
                else {
                    continue;
                };
                if (space.as_str(), key.as_str()) == (APPEARANCE, "color-scheme") {
                    if let Some(scheme) = number(&value) {
                        changed(scheme == 1);
                    }
                }
            }
        };
        // Without it the look is only read once.
        let _ = std::thread::Builder::new()
            .name("desktop-look".into())
            .spawn(watch);
    }

    /// The part of the monitor `name` that Plasma's bars leave free: x, y, width, height.
    pub fn free_area(&self, name: &str) -> Option<[i32; 4]> {
        let plasma = Proxy::new(
            self.0.as_ref()?,
            "org.kde.plasmashell",
            "/StrutManager",
            "org.kde.PlasmaShell.StrutManager",
        )
        .ok()?;
        let ((x, y, w, h),): ((i32, i32, i32, i32),) =
            plasma.call("availableScreenRect", &(name,)).ok()?;
        (w > 0 && h > 0).then_some([x, y, w, h])
    }
}

/// The number in a value, which some portals wrap twice.
fn number(value: &Value<'_>) -> Option<u32> {
    match value {
        Value::U32(number) => Some(*number),
        Value::Value(inner) => number(inner),
        _ => None,
    }
}

/// GNOME's older setting, which others follow too.
fn no_animations() -> bool {
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "enable-animations"])
        .output()
        .is_ok_and(|out| out.stdout.starts_with(b"false"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scheme_is_read_however_the_portal_wraps_it() {
        let once = Value::from(1_u32);
        let twice = Value::Value(Box::new(Value::from(2_u32)));
        assert_eq!((number(&once), number(&twice)), (Some(1), Some(2)));
        assert_eq!(number(&Value::from("dark")), None);
    }
}
