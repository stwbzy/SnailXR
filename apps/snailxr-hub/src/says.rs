//! What the window says: the state in one sentence, each check of the PC and the errors, in the
//! user's language. The programs underneath speak English; what they say is translated here when
//! it is known and shown as it is when not.

use std::time::Instant;

use snail_hub_core::daemon::{DaemonStatus, PairingOutcome};
use snail_hub_core::preflight::{Check, Status};
use snail_hub_core::scripts::Selection;
use snail_hub_core::server_link::{CaptureMethod, Frames};
use snail_hub_core::usb::{UsbInfo, UsbState};
use snail_hub_core::CONTROL_PORT;
use snail_ui::Language;

use crate::model::{Link, Model, Page, Setup, Ssw};
use crate::worker::{
    OBS_INSTALLED, OBS_REMOVED, REGISTERED, ROBLOX_LAUNCHED, ROBLOX_READY, ROBLOX_REMOVED, UPDATED,
    UPDATED_LATER, USB_CONNECTED, USB_READY,
};

/// English or Spanish.
pub fn t<'a>(language: Language, en: &'a str, es: &'a str) -> &'a str {
    match language {
        Language::English => en,
        Language::Spanish => es,
    }
}

/// Name of a page.
pub fn page(language: Language, page: Page) -> &'static str {
    let (en, es) = match page {
        Page::Home => ("SnailXR", "SnailXR"),
        Page::Video => ("Video", "Vídeo"),
        Page::Headsets => ("Headsets", "Visores"),
        Page::Pc => ("This PC", "Este PC"),
        Page::Log => ("Log", "Registro"),
    };
    t(language, en, es)
}

/// Name of an SSW mode.
pub fn ssw(language: Language, mode: Ssw) -> &'static str {
    let (en, es) = match mode {
        Ssw::Off => ("Off", "Apagado"),
        Ssw::Half => ("Half", "Mitad"),
        Ssw::Auto => ("Auto", "Auto"),
    };
    t(language, en, es)
}

/// Disclosure button label for the per-stage performance breakdown.
pub fn perf_toggle(language: Language, open: bool) -> &'static str {
    if open {
        t(language, "Hide details", "Ocultar detalles")
    } else {
        t(language, "Show details", "Ver detalles")
    }
}

/// Heading for the segmented latency budget bar.
pub fn perf_latency_title(language: Language) -> &'static str {
    t(language, "Frame latency", "Latencia por fotograma")
}

/// Label for the live effective bitrate row.
pub fn perf_bitrate_label(language: Language) -> &'static str {
    t(language, "Live bitrate", "Bitrate real")
}

/// Label for the active resolution row.
pub fn perf_resolution_label(language: Language) -> &'static str {
    t(language, "Resolution", "Resolución")
}

/// Label for the dropped frames row.
pub fn perf_dropped_label(language: Language) -> &'static str {
    t(language, "Dropped frames", "Fotogramas perdidos")
}

/// Label for the active desktop capture method row.
pub fn capture_method_label(language: Language) -> &'static str {
    t(language, "Capture", "Captura")
}

/// Concise human-readable indicator for the active desktop capture backend.
pub fn capture_method_value(language: Language, method: CaptureMethod) -> &'static str {
    match method {
        CaptureMethod::Kms => t(language, "KMS (zero-overhead)", "KMS (sin sobrecarga)"),
        CaptureMethod::PortalPipeWire => t(
            language,
            "Portal PipeWire (no root)",
            "Portal PipeWire (sin root)",
        ),
        CaptureMethod::None => t(language, "Inactive", "Inactiva"),
    }
}

/// Label for the headset battery row.
pub fn perf_battery_label(language: Language) -> &'static str {
    t(language, "Headset battery", "Batería del visor")
}

/// Formatted headset battery reading, or `-` when not yet reported.
pub fn perf_battery_value(
    language: Language,
    percent: Option<u8>,
    charging: Option<bool>,
) -> String {
    match (percent, charging) {
        (Some(pct), Some(true)) => {
            format!("{pct}% · {}", t(language, "charging", "cargando"))
        }
        (Some(pct), _) => format!("{pct}%"),
        (None, _) => "-".to_owned(),
    }
}

/// What the server is doing, for the picture of the headset and the icon in the tray.
#[derive(Clone, Debug, PartialEq)]
pub enum Pose {
    /// Nothing runs.
    Asleep,
    /// On its way up.
    Rising,
    /// Something failed.
    Fallen,
    /// Running and waiting (for the headset, or for a game).
    Waiting,
    /// A game is being sent: who makes the frames of a second.
    Playing(Frames),
    /// The pairing code to type in the headset.
    Code(String),
}

/// The main button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Main {
    /// Start the server.
    Start,
    /// Stop it.
    Stop,
    /// Install SnailXR for this user.
    Install,
    /// The same, after it failed.
    Retry,
    /// Go on without (or after) the permissions.
    Continue,
    /// Something is on its way: the button waits.
    Wait,
    /// Nothing to press.
    None,
}

/// The state of SnailXR in a sentence, and what goes with it.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    /// The sentence.
    pub title: String,
    /// What it means or what to do.
    pub body: String,
    /// What it is doing.
    pub pose: Pose,
    /// The button.
    pub main: Main,
    /// The administrator steps fix this: offer them.
    pub fix: bool,
    /// Which of the first three steps this is: install, permissions, headset.
    pub step: Option<u8>,
}

impl Face {
    fn new(title: &str, body: &str, pose: Pose, main: Main) -> Self {
        Self {
            title: title.to_owned(),
            body: body.to_owned(),
            pose,
            main,
            fix: false,
            step: None,
        }
    }
}

/// The face SnailXR has now.
pub fn face(model: &Model, now: Instant) -> Face {
    let l = model.language;
    if model.leaving {
        return Face::new(
            t(l, "Closing", "Cerrando"),
            t(
                l,
                "Stopping the server first.",
                "Primero se detiene el servidor.",
            ),
            Pose::Asleep,
            Main::None,
        );
    }
    if let Some(face) = setup(l, &model.setup) {
        return face;
    }
    let status = match (&model.link, model.daemon()) {
        (Link::Booting, _) | (Link::Up, None) => {
            return Face::new(
                t(l, "Starting", "Iniciando"),
                t(
                    l,
                    "It takes a couple of seconds.",
                    "Tarda un par de segundos.",
                ),
                Pose::Asleep,
                Main::Wait,
            )
        }
        (Link::Down(error), _) => {
            let body = t(
                l,
                "Trying again every few seconds.",
                "Se vuelve a intentar cada pocos segundos.",
            );
            return Face::new(
                t(
                    l,
                    "The server manager does not answer",
                    "El gestor del servidor no responde",
                ),
                &format!("{} {body}", sentence(&reason(l, error))),
                Pose::Fallen,
                Main::None,
            );
        }
        (Link::Up, Some(status)) => status,
    };
    match status.state.as_str() {
        "running" | "degraded" => running(model, status, now),
        "starting" => Face::new(
            t(l, "Starting", "Iniciando"),
            &match model.server_error() {
                None => t(
                    l,
                    "It takes a couple of seconds.",
                    "Tarda un par de segundos.",
                )
                .to_owned(),
                Some(error) => {
                    let again = t(l, "Trying again.", "Se vuelve a intentar.");
                    format!("{again} {}", sentence(&failure(l, error)))
                }
            },
            Pose::Rising,
            Main::Stop,
        ),
        "stopping" => Face::new(
            t(l, "Stopping", "Deteniendo"),
            t(
                l,
                "It takes a couple of seconds.",
                "Tarda un par de segundos.",
            ),
            Pose::Asleep,
            Main::Wait,
        ),
        "failed" => Face::new(
            t(
                l,
                "The server stopped by itself",
                "El servidor se ha parado",
            ),
            &sentence(&match model.server_error() {
                Some(error) => failure(l, error),
                None => reason(l, status.reason.as_deref().unwrap_or_default()),
            }),
            Pose::Fallen,
            Main::Start,
        ),
        _ if status.foreign_server => Face::new(
            t(
                l,
                "Another server is running",
                "Ya hay otro servidor en marcha",
            ),
            &match l {
                Language::English => format!(
                    "Another SnailXR is using port {CONTROL_PORT}. Close it to start this one."
                ),
                Language::Spanish => format!(
                    "Otro SnailXR usa el puerto {CONTROL_PORT}. Ciérralo para iniciar este."
                ),
            },
            Pose::Asleep,
            Main::None,
        ),
        _ => Face::new(
            t(l, "Server stopped", "Servidor detenido"),
            t(
                l,
                "Start it, put the headset on and open SnailXR.",
                "Inícialo, ponte el visor y abre SnailXR.",
            ),
            Pose::Asleep,
            Main::Start,
        ),
    }
}

/// Why the server died, and what to do when it is known.
fn failure(l: Language, error: &str) -> String {
    if error.contains("hardware encode open") {
        return t(
            l,
            "The graphics card cannot encode video. Install its VA-API driver: intel-media-driver for Intel (intel-media-va-driver-non-free in Debian and Ubuntu), mesa-va-drivers for AMD (mesa-va-drivers-freeworld in Fedora)",
            "La tarjeta gráfica no puede codificar vídeo. Instala su driver VA-API: intel-media-driver para Intel (intel-media-va-driver-non-free en Debian y Ubuntu), mesa-va-drivers para AMD (mesa-va-drivers-freeworld en Fedora)",
        )
        .to_owned();
    }
    if error.contains("Address already in use") {
        return t(
            l,
            "Another program uses the ports of SnailXR, 39450 to 39452",
            "Otro programa usa los puertos de SnailXR, del 39450 al 39452",
        )
        .to_owned();
    }
    // The Log has it whole.
    let short: String = error.chars().take(160).collect();
    if short.len() < error.len() {
        format!("{}…", short.trim_end())
    } else {
        short
    }
}

/// The first step, until it is done.
fn setup(l: Language, setup: &Setup) -> Option<Face> {
    let face = match setup {
        Setup::Done => return None,
        Setup::Missing => Face::new(
            t(l, "Install SnailXR", "Instala SnailXR"),
            t(
                l,
                "Only for your user and without a password. Steam VR games will be seen in your headset, and you can undo it.",
                "Solo para tu usuario y sin contraseña. Los juegos de VR de Steam se verán en tu visor, y se puede deshacer.",
            ),
            Pose::Asleep,
            Main::Install,
        ),
        Setup::Installing => Face::new(
            t(l, "Installing", "Instalando"),
            t(
                l,
                "It takes a couple of seconds.",
                "Tarda un par de segundos.",
            ),
            Pose::Rising,
            Main::Wait,
        ),
        Setup::Failed(error) => Face::new(
            t(l, "It could not be installed", "No se ha podido instalar"),
            &sentence(&reason(l, error)),
            Pose::Fallen,
            Main::Retry,
        ),
    };
    Some(Face {
        step: Some(1),
        ..face
    })
}

/// The second step: what the missing permissions are for.
fn permits(l: Language, missing: Selection) -> Face {
    let uses: Vec<&str> = [
        (
            missing.firewall,
            t(
                l,
                "to let the headset find this PC",
                "para que el visor encuentre este PC",
            ),
        ),
        (
            missing.capture,
            t(
                l,
                "to show the desktop in VR",
                "para ver el escritorio en VR",
            ),
        ),
        (
            missing.uinput,
            t(l, "to use the mouse from VR", "para usar el ratón desde VR"),
        ),
        (
            missing.standable_ports,
            t(
                l,
                "to reserve Standable FBE's ports",
                "para reservar los puertos de Standable FBE",
            ),
        ),
    ]
    .into_iter()
    .filter_map(|(wanted, text)| wanted.then_some(text))
    .collect();
    let uses = join(l, &uses);
    let body = match l {
        Language::English => format!(
            "They are needed {uses}. Copy the command and paste it in a terminal; it is run only once."
        ),
        Language::Spanish => format!(
            "Hacen falta {uses}. Copia la orden y pégala en una terminal; se hace una sola vez."
        ),
    };
    Face {
        fix: true,
        step: Some(2),
        ..Face::new(
            t(l, "Some permissions are missing", "Faltan unos permisos"),
            &body,
            Pose::Waiting,
            Main::Continue,
        )
    }
}

/// "a, b y c".
fn join(language: Language, parts: &[&str]) -> String {
    let and = t(language, " and ", " y ");
    match parts {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [first @ .., last] => format!("{}{and}{last}", first.join(", ")),
    }
}

/// "Step 1 of 3".
pub fn step(language: Language, step: u8) -> String {
    match language {
        Language::English => format!("Step {step} of 3"),
        Language::Spanish => format!("Paso {step} de 3"),
    }
}

/// What a headset on a USB cable adds to «waiting for the headset»; empty without one.
fn usb_note(l: Language, usb: Option<&UsbInfo>) -> &'static str {
    let Some(usb) = usb else {
        return "";
    };
    match usb.state {
        UsbState::Ready if usb.slow_cable() => t(
            l,
            " Cable found (USB 2.0: up to 250 Mbps). Or choose «USB cable».",
            " Cable detectado (USB 2.0: hasta 250 Mbps). O elige «Cable USB».",
        ),
        UsbState::Ready => t(
            l,
            " Cable found: or choose «USB cable».",
            " Cable detectado: o elige «Cable USB».",
        ),
        UsbState::Unauthorized => t(
            l,
            " For the cable, allow USB debugging in the headset.",
            " Para usar el cable, permite la depuración USB en el visor.",
        ),
        UsbState::NoAdb => t(
            l,
            " For the cable, install adb (android-tools).",
            " Para usar el cable, instala adb (android-tools).",
        ),
        UsbState::Failed(_) => t(
            l,
            " The cable could not be prepared: see the Log.",
            " No se pudo preparar el cable: mira el Registro.",
        ),
    }
}

fn running(model: &Model, status: &DaemonStatus, now: Instant) -> Face {
    let l = model.language;
    let left = model.pairing_remaining(now).filter(|left| !left.is_zero());
    if let (Some(pairing), Some(left)) = (&status.pairing, left) {
        let seconds = left.as_secs();
        let clock = format!("{}:{:02}", seconds / 60, seconds % 60);
        let who = headset(l, &pairing.headset);
        let mut body = match l {
            Language::English => {
                format!("{who} wants to connect for the first time. Expires in {clock}.")
            }
            Language::Spanish => {
                format!("{who} quiere conectarse por primera vez. Caduca en {clock}.")
            }
        };
        if let Some(tries) = status.outcome.as_ref().and_then(|o| wrong_code(l, o)) {
            body = format!("{tries} {body}");
        }
        return Face::new(
            t(
                l,
                "Type this code in the headset",
                "Escribe este código en el visor",
            ),
            &body,
            Pose::Code(pairing.code.clone()),
            Main::Stop,
        );
    }
    let pose = match &status.video {
        Some(video) if status.headset.is_some() && video.game => Pose::Playing(video.frames()),
        _ => Pose::Waiting,
    };
    if let Some(missing) = model.permits().filter(|_| status.headset.is_none()) {
        return permits(l, missing);
    }
    let blind = status.state == "degraded";
    if blind && model.capture_denied() && !model.permits_done && status.headset.is_none() {
        return Face {
            title: t(
                l,
                "The desktop is not visible in VR",
                "El escritorio no se ve en VR",
            )
            .to_owned(),
            body: t(
                l,
                "Games do work. A permission is missing, given only once: copy the command and paste it in a terminal.",
                "Los juegos sí funcionan. Falta un permiso que se da una sola vez: copia la orden y pégala en una terminal.",
            )
            .to_owned(),
            pose,
            main: Main::Continue,
            fix: true,
            step: None,
        };
    }
    // The user knows about the permission, or it is not what is wrong.
    let blind = match (blind, model.capture_denied()) {
        (false, _) => "",
        (true, true) => t(
            l,
            " The desktop will not be seen: its permission is in This PC.",
            " El escritorio no se verá: su permiso está en Este PC.",
        ),
        (true, false) => t(
            l,
            " The desktop cannot be captured: the Log says why.",
            " No se puede capturar el escritorio: el Registro dice por qué.",
        ),
    };
    let Some(name) = &status.headset else {
        let pc = status
            .ready
            .as_ref()
            .and_then(|r| r.name.as_deref())
            .unwrap_or("SnailXR");
        let body = match status.outcome.as_ref().and_then(|o| blocked(l, o)) {
            Some(text) => text,
            None => match l {
                Language::English => format!("Open SnailXR in the headset and choose {pc}."),
                Language::Spanish => format!("Abre SnailXR en el visor y elige {pc}."),
            },
        };
        let body = format!("{body}{}{blind}", usb_note(l, status.usb.as_ref()));
        return Face {
            step: model.is_new().then_some(3),
            ..Face::new(
                t(l, "Waiting for the headset", "Esperando al visor"),
                &body,
                Pose::Waiting,
                Main::Stop,
            )
        };
    };
    let name = headset(l, name);
    let title = match l {
        Language::English => format!("{name} connected"),
        Language::Spanish => format!("{name} conectado"),
    };
    let body = match &status.video {
        Some(video) if video.game => since(l, video.uptime_s),
        _ if model.taken() => t(
            l,
            "Steam games open with another VR program. Change it in This PC.",
            "Los juegos de Steam se abren con otro programa de VR. Cámbialo en Este PC.",
        )
        .to_owned(),
        _ => t(
            l,
            "No VR game is open.",
            "No hay ningún juego de VR abierto.",
        )
        .to_owned(),
    };
    let body = format!("{body}{blind}");
    Face::new(&title, &body, pose, Main::Stop)
}

/// The server's uptime in words.
fn since(language: Language, seconds: u64) -> String {
    let (hours, minutes) = (seconds / 3_600, seconds / 60 % 60);
    let spanish = language == Language::Spanish;
    let count = |n: u64, en: &str, es: &str| {
        let word = if spanish { es } else { en };
        format!("{n} {word}{}", if n == 1 { "" } else { "s" })
    };
    let time = match (hours, minutes) {
        (0, 0) => t(language, "less than a minute", "menos de un minuto").to_owned(),
        (0, m) => count(m, "minute", "minuto"),
        (h, 0) => count(h, "hour", "hora"),
        (h, m) => format!("{h} h {m} min"),
    };
    if spanish {
        format!("En marcha desde hace {time}.")
    } else {
        format!("Running for {time}.")
    }
}

fn headset(language: Language, name: &str) -> String {
    match name.trim() {
        "" => t(language, "The headset", "El visor").to_owned(),
        name => name.to_owned(),
    }
}

fn wrong_code(language: Language, outcome: &PairingOutcome) -> Option<String> {
    if outcome.result != "wrong_code" {
        return None;
    }
    Some(match (language, outcome.attempts_left) {
        (Language::English, Some(1)) => "Wrong code, one try left.".into(),
        (Language::English, Some(n)) => format!("Wrong code, {n} tries left."),
        (Language::English, None) => "Wrong code.".into(),
        (Language::Spanish, Some(1)) => "Código incorrecto, queda un intento.".into(),
        (Language::Spanish, Some(n)) => format!("Código incorrecto, quedan {n} intentos."),
        (Language::Spanish, None) => "Código incorrecto.".into(),
    })
}

/// A headset that may not try again yet.
fn blocked(language: Language, outcome: &PairingOutcome) -> Option<String> {
    if !matches!(outcome.result.as_str(), "locked" | "rate_limited") {
        return None;
    }
    Some(match (language, outcome.retry_after_s) {
        (Language::English, Some(s)) => {
            format!("Too many wrong codes. The headset can try again in {s} s.")
        }
        (Language::English, None) => "Too many wrong codes. Wait a little.".into(),
        (Language::Spanish, Some(s)) => {
            format!("Demasiados códigos incorrectos. El visor puede reintentar en {s} s.")
        }
        (Language::Spanish, None) => "Demasiados códigos incorrectos. Espera un poco.".into(),
    })
}

/// What an SSW mode does, for the refresh rate in use.
pub fn why(language: Language, mode: Option<&str>, hz: u32) -> String {
    let half = hz / 2;
    match (language, mode) {
        (Language::English, Some("off")) => {
            "If a frame is missing, the headset repeats the last one and motion jumps.".into()
        }
        (Language::Spanish, Some("off")) => {
            "Si falta un frame, el visor repite el anterior y el movimiento da un salto.".into()
        }
        (Language::English, Some("locked-half")) => {
            format!("The game runs at a steady {half} fps and the headset makes the other {half}. For heavy worlds.")
        }
        (Language::Spanish, Some("locked-half")) => {
            format!("El juego va a {half} fps fijos y el visor genera los otros {half}. Para mundos pesados.")
        }
        (Language::English, Some("auto")) => {
            format!("The game runs at {hz} fps and the headset makes only the frames that do not arrive.")
        }
        (Language::Spanish, Some("auto")) => {
            format!("El juego va a {hz} fps y el visor genera solo los frames que no llegan.")
        }
        (Language::English, Some("adaptive")) => {
            "Set to Adaptive from the headset: it switches between Auto and Half with the load."
                .into()
        }
        (Language::Spanish, Some("adaptive")) => {
            "Está en Adaptativo desde el visor: cambia entre Auto y Mitad según la carga.".into()
        }
        _ => String::new(),
    }
}

/// First letter up, full stop at the end.
pub fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let stop = if text.ends_with(['.', '!', '?', '…']) {
        ""
    } else {
        "."
    };
    format!("{}{}{stop}", first.to_uppercase(), chars.as_str())
}

/// Why something failed, in the user's language when the cause is a known one.
pub fn reason(language: Language, text: &str) -> String {
    if text == "unknown request" {
        return t(
            language,
            "The server manager in use is an older version. Quit and stop, then open the app again",
            "El gestor en marcha es de una versión anterior. Sal y detén, y abre la app otra vez",
        )
        .to_owned();
    }
    if text.contains("error [missing_setcap]") {
        return t(
            language,
            "setcap is not installed (install libcap / libcap2-bin) before installing snail-capture",
            "Falta setcap (instala libcap o libcap2-bin) antes de instalar snail-capture",
        )
        .to_owned();
    }
    if text.contains("error [missing_sysctl]") {
        return t(
            language,
            "sysctl is not installed (install procps) before reserving Standable ports",
            "Falta sysctl (instala procps) antes de reservar los puertos de Standable",
        )
        .to_owned();
    }
    match text {
        USB_CONNECTED => {
            return t(
                language,
                USB_CONNECTED,
                "Cable USB listo. Abriendo SnailXR en el visor",
            )
            .to_owned();
        }
        USB_READY => {
            return t(
                language,
                USB_READY,
                "Cable USB listo. Abre SnailXR en el visor y elige Cable USB",
            )
            .to_owned();
        }
        "no Quest on a USB cable" => {
            return t(
                language,
                "No Quest detected on a USB cable",
                "No se ha detectado ningún Quest por cable USB",
            )
            .to_owned();
        }
        "adb is not installed (android-tools)" => {
            return t(
                language,
                "adb is not installed (install android-tools)",
                "Falta adb (instala android-tools)",
            )
            .to_owned();
        }
        "adb devices failed" => {
            return t(
                language,
                "adb could not list USB devices",
                "adb no pudo listar los dispositivos USB",
            )
            .to_owned();
        }
        "allow USB debugging inside the headset" => {
            return t(
                language,
                "Allow USB debugging inside the headset",
                "Permite la depuración USB dentro del visor",
            )
            .to_owned();
        }
        _ => {}
    }
    if text.starts_with("adb reverse ") && text.ends_with(" failed") {
        return t(
            language,
            "Could not forward the server ports over USB (adb reverse failed)",
            "No se pudieron reenviar los puertos del servidor por USB (falló adb reverse)",
        )
        .to_owned();
    }
    if language == Language::English {
        return text.to_owned();
    }
    match text {
        "Headset forgotten" => return "Visor olvidado".to_owned(),
        "All headsets forgotten" => return "Todos los visores olvidados".to_owned(),
        REGISTERED => return "Los juegos de Steam usan SnailXR".to_owned(),
        OBS_INSTALLED => {
            return "Plugin de OBS instalado. Reinicia OBS y añade la fuente SnailXR (vista VR)"
                .to_owned()
        }
        OBS_REMOVED => return "Plugin de OBS quitado".to_owned(),
        ROBLOX_LAUNCHED => return "Abriendo Roblox VR".to_owned(),
        ROBLOX_READY => return "Roblox VR está listo para jugar".to_owned(),
        ROBLOX_REMOVED => return "Roblox VR quitado".to_owned(),
        "Roblox updated to a newer build not supported yet" => {
            return "Roblox se actualizó a una versión nueva aún no compatible. Espera a la próxima actualización del perfil".to_owned();
        }
        "Sober Roblox APKs were not found; launch Sober once first" => {
            return "No se encontraron los archivos de Roblox en Sober. Ábrelo una vez para descargar Roblox".to_owned();
        }
        "bubblewrap (bwrap) is required for the Roblox VR sandbox" => {
            return "Instala bubblewrap (bwrap) para aislar Roblox VR de forma segura".to_owned();
        }
        "python3 is required to run the Roblox VR launcher" => {
            return "Instala python3 para preparar y abrir Roblox VR".to_owned();
        }
        "SnailXR OpenXR runtime is missing; reinstall SnailXR first" => {
            return "Falta el runtime OpenXR de SnailXR. Reinstala SnailXR primero".to_owned();
        }
        "curl is required to download Roblox VR" => {
            return "Instala curl para descargar Roblox VR automáticamente".to_owned();
        }
        "tar is required to unpack Roblox VR" => {
            return "Instala tar para descomprimir Roblox VR".to_owned();
        }
        "download verification failed (SHA-256 mismatch)" => {
            return "La verificación de la descarga falló (SHA-256 no coincide). Inténtalo de nuevo".to_owned();
        }
        "could not download the Roblox VR package" => {
            return "No se pudo descargar el paquete de Roblox VR. Comprueba tu conexión o inténtalo más tarde".to_owned();
        }
        "another Roblox VR setup is already running" => {
            return "Ya hay una instalación de Roblox VR en curso".to_owned();
        }
        "could not open browser" => return "No se pudo abrir el navegador".to_owned(),
        "could not launch Sober" => return "No se pudo abrir Sober".to_owned(),
        "no clipboard available" => return "No se puede usar el portapapeles".to_owned(),
        "Connect this PC to the headset's local network so the firewall rule knows which network to allow" => {
            return "Conecta este PC a la red local del visor para que el cortafuegos sepa qué red permitir"
                .to_owned();
        }
        "nothing selected" => return "No hay ningún paso seleccionado".to_owned(),
        "this SnailXR build does not include the OBS plugin" => {
            return "Esta versión de SnailXR no incluye el plugin de OBS".to_owned();
        }
        "the server closed the connection without an answer" => {
            return "El servidor cerró la conexión sin responder".to_owned();
        }
        "not a setting" => return "Ajuste desconocido".to_owned(),
        "SnailXR Server is already running (its daemon answers)" => {
            return "SnailXR Server ya está en marcha".to_owned();
        }
        "the installer failed and did not say why" => {
            return "El instalador falló sin indicar el motivo".to_owned();
        }
        _ => {}
    }
    if let Some(what) = text.strip_suffix(UPDATED) {
        return format!("{what} instalado");
    }
    if let Some(what) = text.strip_suffix(UPDATED_LATER) {
        return format!("{what} instalado. Detén el servidor e inícialo para usarlo");
    }
    if text.contains("cannot load: libva") {
        return "Falta libva. Instálala y vuelve a intentarlo: «libva» en Arch y Fedora, «libva2 libva-drm2» en Debian y Ubuntu".to_owned();
    }
    if let Some((_, rest)) = text.split_once("cannot load: ") {
        let libs = rest.split(';').next().unwrap_or(rest).trim();
        return format!("Faltan bibliotecas del sistema para ejecutar SnailXR ({libs})");
    }
    if text.contains("cannot detect glibc") {
        return "No se detectó glibc (las distribuciones con musl no son compatibles)".to_owned();
    }
    if let Some((_, rest)) = text.split_once("needs glibc ") {
        let needed = rest
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .next()
            .filter(|v| !v.is_empty());
        return match needed {
            Some(ver) => {
                format!("Este sistema es demasiado antiguo para SnailXR: necesita glibc {ver} o posterior")
            }
            None => "Este sistema es demasiado antiguo para SnailXR: necesita una versión más reciente de glibc"
                .to_owned(),
        };
    }
    if text.contains("this build needs glibc") {
        return "Este sistema es demasiado antiguo para SnailXR: necesita glibc 2.31 o posterior"
            .to_owned();
    }
    if text.contains("conflict:") && text.contains("39450-39452") {
        return "Conflicto de autoarranque: snailxr.service y SnailXR Server pelearían por los puertos 39450-39452"
            .to_owned();
    }
    if text.starts_with("the capture helper is not staged yet") {
        return "El asistente de captura aún no está preparado".to_owned();
    }
    if text.contains("OBS Studio is not installed") {
        return "OBS Studio no está instalado".to_owned();
    }
    if text.contains("flatpak override ") {
        return "No se pudo actualizar el permiso de Flatpak para OBS".to_owned();
    }
    if text.starts_with("settings: ") {
        return "No se pudieron guardar los ajustes".to_owned();
    }
    let missing = text.contains("No such file") || text.contains("os error 2");
    if text.starts_with("cannot start ") && missing {
        let program = text
            .trim_start_matches("cannot start ")
            .split(':')
            .next()
            .unwrap_or_default();
        return format!("Falta un programa: {program}");
    }
    if let Some((who, rest)) = text.split_once(" failed ") {
        if let Some((times, last)) = rest.split_once(" times in a row (last: ") {
            let last = last
                .trim_end_matches(')')
                .replace("exit", "código")
                .replace("signal", "señal");
            let who = match who {
                "server" => "El servidor",
                "capture" => "La captura",
                who => who,
            };
            return format!("{who} ha fallado {times} veces seguidas ({last}). Mira el registro");
        }
    }
    if text.contains("another server already listens") {
        return format!("Otro servidor ya usa el puerto {CONTROL_PORT}");
    }
    if text.contains("daemon is not running") {
        return "El gestor no está en marcha".to_owned();
    }
    if text.contains("did not come up") {
        return "El gestor no ha arrancado".to_owned();
    }
    if text.contains("local network") && text.contains("unknown") {
        return "El cortafuegos necesita conocer tu red local: conecta el PC a la red del visor e inténtalo otra vez".to_owned();
    }
    if text.contains("not installed for this user yet") {
        return "SnailXR Server aún no está instalado para este usuario: termina primero la instalación"
            .to_owned();
    }
    if text.contains("a file of another program is in the way") {
        return "Un archivo de otro programa estorba; bórralo a mano primero".to_owned();
    }
    if text.contains("no autostart the app can set up") {
        return "Esta sesión no tiene autoarranque automático: añade la línea mostrada a su configuración"
            .to_owned();
    }
    if text.contains("cannot be quoted safely") || text.contains("not valid UTF-8") {
        return "La ruta donde está instalado SnailXR contiene caracteres no compatibles con el autoarranque"
            .to_owned();
    }
    if text.contains("systemctl --user") && text.contains("could not run") {
        return "No se pudo ejecutar «systemctl --user»".to_owned();
    }
    if let Some(rest) = text.strip_prefix("systemctl --user ") {
        if let Some(cmd) = rest.strip_suffix(" failed") {
            return format!("Falló «systemctl --user {cmd}»");
        }
    }
    text.to_owned()
}

/// A check of the PC in two short texts: what was looked at and how it is.
pub fn check(language: Language, check: &Check) -> (String, String) {
    let ok = matches!(check.status, Status::Ok | Status::Note);
    let name = match check.id {
        "runtime" => ("SnailXR", "SnailXR"),
        "openvr" => ("Steam VR games", "Juegos de VR de Steam"),
        "gpu" => ("Graphics card", "Tarjeta gráfica"),
        "encoder" => ("Video encoder", "Codificador de vídeo"),
        "vulkan" => ("Vulkan", "Vulkan"),
        "audio" => ("Sound", "Sonido"),
        "lan" => ("Local network", "Red local"),
        "server_running" | "ports" => ("Ports", "Puertos"),
        "firewall" => ("Firewall", "Cortafuegos"),
        "uinput" => ("Mouse and keyboard from VR", "Ratón y teclado desde VR"),
        "capture" | "capture_probe" | "capture_version" => ("Desktop in VR", "Escritorio en VR"),
        "standable_ports" => ("Standable FBE ports", "Puertos de Standable FBE"),
        "service" => ("System service", "Servicio del sistema"),
        other => (other, other),
    };
    let name = t(language, name.0, name.1).to_owned();
    let spanish = match (check.id, ok) {
        ("openvr", true) => "Se abren con SnailXR.",
        ("openvr", false) => "Se abren con otro programa de VR.",
        ("runtime", false) => "SnailXR no está instalado para este usuario.",
        ("gpu", true) => "Se puede usar.",
        ("gpu", false) => {
            "Tu usuario no puede usarla. Añádelo al grupo «render» y vuelve a entrar."
        }
        ("encoder", true) if check.message.starts_with("NVENC") => "Codifica con NVENC de NVIDIA.",
        ("encoder", true) => "Puede codificar HEVC.",
        ("encoder", false) if check.message.contains("not HEVC") => {
            "Solo codifica H.264. Funciona, con algo menos de calidad."
        }
        ("encoder", false) if check.message.contains("vainfo is not") => {
            "No se puede comprobar: falta vainfo (libva-utils)."
        }
        ("encoder", false) => "No hay ningún codificador de vídeo que funcione.",
        ("vulkan", true) => "Está instalado.",
        ("vulkan", false) => "Falta libvulkan.so.1. Instala vulkan-icd-loader o libvulkan1.",
        ("audio", true) => "El servidor de sonido responde.",
        ("audio", false) if check.status == Status::Fail => {
            "Falta pactl. Instala pipewire-pulse o pulseaudio-utils."
        }
        ("audio", false) => "El servidor de sonido no responde.",
        ("lan", false) => "Conecta el PC a la misma red que el visor.",
        ("server_running", true) => "Los puertos de SnailXR están libres.",
        ("server_running", false) => "Los usa un servidor SnailXR en marcha.",
        ("ports", _) => "Otro programa usa los puertos 39450 o 39452.",
        ("firewall", true) if check.message.starts_with("no active") => "No hay ninguno activo.",
        ("firewall", true) => "Deja pasar a SnailXR.",
        ("firewall", false) if check.message.contains("cannot be read") => {
            "No se puede leer. Si el visor no encuentra este PC, abre los puertos 39450 a 39452."
        }
        ("firewall", false) => "Cierra los puertos de SnailXR: el visor no encontrará este PC.",
        ("uinput", true) => "El permiso está dado.",
        ("uinput", false) => "Falta un permiso para controlar el PC desde el visor.",
        ("capture", true) => "El permiso está dado.",
        ("capture", false) => "Falta un permiso para ver el monitor desde el visor.",
        ("capture_probe", true) => "Se puede leer el monitor.",
        ("capture_probe", false) => "Tiene permiso, pero no consigue leer el monitor.",
        ("capture_version", _) => "El programa de captura instalado es de otra versión.",
        ("standable_ports", true) => "Los puertos 39741-39742 están reservados.",
        ("standable_ports", false) => {
            "Los puertos 39741-39742 no están reservados: otro programa puede ocuparlos antes que Standable."
        }
        _ => "",
    };
    let message = match (language, check.id) {
        (Language::Spanish, "lan") if ok => check
            .message
            .replace("local network ", "Red ")
            .replace(" on ", " por ")
            .replace(", this PC is ", ", este PC es "),
        (Language::Spanish, "runtime") if ok => check
            .message
            .replace("version ", "Versión ")
            .replace(" installed", " instalada"),
        (Language::Spanish, "service") => check.message.replace(
            " is running and would conflict with this app",
            " está en marcha y choca con esta app",
        ),
        (Language::Spanish, _) if !spanish.is_empty() => return (name, spanish.to_owned()),
        _ => check.message.clone(),
    };
    let mut body = sentence(&message);
    if let Some(fix) = check.fix.as_deref().filter(|_| !ok) {
        body = format!("{body} {}", sentence(fix));
    }
    (name, body)
}

/// Checks worth a row: what is fine and says nothing new is left out.
/// The ports are in use while our own server runs, as they should.
pub fn worth_showing(model: &Model, check: &Check) -> bool {
    match check.id {
        "capture_running" => false,
        "vulkan" => check.status != Status::Ok,
        "server_running" => model.daemon().is_none_or(|s| s.server_pid.is_none()),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::Theme;
    use crate::samples;
    use crate::worker::Update;
    use snail_hub_core::daemon::LogEntry;
    use std::time::Duration;

    fn model(status: DaemonStatus) -> Model {
        let mut model = Model::new(Language::Spanish, Theme::Auto, true);
        let now = Instant::now();
        model.apply(Update::Status(Box::new(status), now), now);
        model
    }

    #[test]
    fn every_state_has_a_sentence_and_the_button_that_makes_sense() {
        let now = Instant::now();
        let see = |status| face(&model(status), now);
        let cases = [
            (samples::status("stopped"), "Servidor detenido", Main::Start),
            (samples::status("starting"), "Iniciando", Main::Stop),
            (samples::status("stopping"), "Deteniendo", Main::Wait),
            (samples::waiting(), "Esperando al visor", Main::Stop),
            (samples::playing(70.0, 2.0), "Quest 3 conectado", Main::Stop),
            (
                samples::pairing(),
                "Escribe este código en el visor",
                Main::Stop,
            ),
            (samples::degraded(), "Quest 3 conectado", Main::Stop),
            (
                DaemonStatus {
                    headset: None,
                    ..samples::degraded()
                },
                "El escritorio no se ve en VR",
                Main::Continue,
            ),
            (samples::failed(), "El servidor se ha parado", Main::Start),
            (
                samples::foreign(),
                "Ya hay otro servidor en marcha",
                Main::None,
            ),
        ];
        for (status, title, main) in cases {
            let face = see(status);
            assert_eq!((face.title.as_str(), face.main), (title, main));
            assert!(face.body.ends_with('.'), "{title}: {}", face.body);
        }
        assert!(
            see(DaemonStatus {
                headset: None,
                ..samples::degraded()
            })
            .fix
        );
        assert!(see(samples::waiting()).body.contains("estudio-pc"));
        assert_eq!(
            face(&Model::new(Language::English, Theme::Auto, true), now).title,
            "Starting"
        );
    }

    #[test]
    fn a_server_that_does_not_start_says_why() {
        let now = Instant::now();
        let mut model = model(samples::failed());
        let line = |source: &str, text: &str| LogEntry {
            seq: 0,
            time: "22:18:04".into(),
            source: source.into(),
            stream: "err".into(),
            text: text.into(),
        };
        let body = |model: &Model| face(model, now).body;
        assert!(body(&model).contains("Mira el registro"));
        let error = "snail-server error: frame IPC start (/x): bind/io failed: hardware encode open: vaInitialize failed";
        model.apply(Update::Log(vec![line("server", error)]), now);
        assert!(body(&model).starts_with("La tarjeta gráfica no puede codificar vídeo."));
        let starting = Update::Status(Box::new(samples::status("starting")), now);
        model.apply(starting, now);
        assert!(body(&model).starts_with("Se vuelve a intentar. La tarjeta"));
        // That was before: this time may go well.
        model.apply(Update::Log(vec![line("hub", "start requested")]), now);
        assert_eq!(body(&model), "Tarda un par de segundos.");
        let long = format!("snail-server error: {}", "ñ ".repeat(200));
        model.apply(Update::Log(vec![line("server", &long)]), now);
        assert!(body(&model).chars().count() < 200 && body(&model).ends_with('…'));
        model.apply(Update::Log(vec![line("server", "READY zero-copy")]), now);
        assert_eq!(body(&model), "Tarda un par de segundos.");
    }

    #[test]
    fn the_first_time_goes_by_three_steps() {
        let now = Instant::now();
        let mut model = Model::new(Language::Spanish, Theme::Auto, true);
        let see = |model: &Model| {
            let face = face(model, now);
            assert!(face.body.ends_with('.'), "{}", face.body);
            (face.step, face.main, face.fix, face.body)
        };
        model.apply(Update::Setup(Setup::Missing), now);
        assert_eq!(see(&model).0, Some(1));
        assert_eq!(see(&model).1, Main::Install);
        let error = "bin/snail-server cannot load: libva.so.2; install libva: Arch 'libva'";
        model.apply(Update::Setup(Setup::Failed(error.into())), now);
        assert_eq!(see(&model).1, Main::Retry);
        assert!(see(&model).3.starts_with("Falta libva."));

        model.apply(Update::Setup(Setup::Done), now);
        model.apply(Update::Status(Box::new(samples::waiting()), now), now);
        model.apply(Update::Paired(Ok(Vec::new())), now);
        assert_eq!(see(&model).0, Some(3), "nothing is missing");
        model.apply(Update::Report(Box::new(samples::report())), now);
        let (step, main, fix, body) = see(&model);
        assert_eq!((step, main, fix), (Some(2), Main::Continue, true));
        assert!(
            body.contains("encuentre este PC y para ver el escritorio"),
            "{body}"
        );
        // The command was run: the firewall still cannot be read, but the capture is there.
        let mut report = samples::report();
        report.checks.retain(|c| c.id != "capture");
        model.apply(Update::Report(Box::new(report)), now);
        assert!(model.permits_done);
        assert_eq!(see(&model).0, Some(3));

        // Without the desktop, by choice or because it fails: still what to do with the headset.
        model.apply(Update::Report(Box::new(samples::report())), now);
        let mut blind = samples::degraded();
        blind.headset = None;
        model.apply(Update::Status(Box::new(blind), now), now);
        let (step, main, fix, body) = see(&model);
        assert_eq!((step, main, fix), (Some(3), Main::Stop, false));
        assert!(body.ends_with("su permiso está en Este PC."), "{body}");
        let mut report = samples::report();
        report.checks.retain(|c| c.id != "capture");
        model.apply(Update::Report(Box::new(report)), now);
        assert!(see(&model).3.ends_with("el Registro dice por qué."));

        // With a headset paired, none of this again.
        model.permits_done = false;
        model.apply(Update::Report(Box::new(samples::report())), now);
        model.apply(Update::Paired(Ok(samples::paired())), now);
        model.apply(Update::Status(Box::new(samples::waiting()), now), now);
        assert_eq!(see(&model).0, None);
    }

    #[test]
    fn a_code_that_ran_out_is_not_shown() {
        let model = model(samples::pairing());
        let now = Instant::now();
        let seen = face(&model, now);
        assert_eq!(seen.pose, Pose::Code("4821".into()));
        assert!(seen.body.contains("Caduca en 1:"), "{}", seen.body);
        let later = face(&model, now + Duration::from_secs(600));
        assert_eq!(later.pose, Pose::Waiting);
    }

    #[test]
    fn known_failures_are_translated_and_the_rest_is_shown_as_it_is() {
        let es = Language::Spanish;
        assert_eq!(
            reason(es, "server failed 6 times in a row (last: exit 1)"),
            "El servidor ha fallado 6 veces seguidas (código 1). Mira el registro"
        );
        assert_eq!(
            reason(
                es,
                "cannot start /home/a/snail-server: No such file or directory (os error 2)"
            ),
            "Falta un programa: /home/a/snail-server"
        );
        assert_eq!(reason(es, "Headset forgotten"), "Visor olvidado");
        assert_eq!(
            reason(
                Language::English,
                "snailxr-admin: error [missing_setcap]: 'setcap' not found"
            ),
            "setcap is not installed (install libcap / libcap2-bin) before installing snail-capture"
        );
        assert_eq!(
            reason(
                es,
                "snailxr-admin: error [missing_setcap]: 'setcap' not found"
            ),
            "Falta setcap (instala libcap o libcap2-bin) antes de instalar snail-capture"
        );
        assert_eq!(
            reason(
                Language::English,
                "snailxr-admin: error [missing_sysctl]: 'sysctl' not found"
            ),
            "sysctl is not installed (install procps) before reserving Standable ports"
        );
        assert_eq!(
            reason(
                es,
                "snailxr-admin: error [missing_sysctl]: 'sysctl' not found"
            ),
            "Falta sysctl (instala procps) antes de reservar los puertos de Standable"
        );
        assert_eq!(
            reason(es, USB_CONNECTED),
            "Cable USB listo. Abriendo SnailXR en el visor"
        );
        assert_eq!(
            reason(es, USB_READY),
            "Cable USB listo. Abre SnailXR en el visor y elige Cable USB"
        );
        assert_eq!(
            reason(es, "allow USB debugging inside the headset"),
            "Permite la depuración USB dentro del visor"
        );
        assert_eq!(
            reason(es, "adb reverse tcp:39451 failed"),
            "No se pudieron reenviar los puertos del servidor por USB (falló adb reverse)"
        );
        assert_eq!(
            reason(es, "hub needs glibc 2.43, this system has 2.35"),
            "Este sistema es demasiado antiguo para SnailXR: necesita glibc 2.43 o posterior"
        );
        assert_eq!(
            reason(es, "bin/snail-spout-bridge cannot load: libfoo.so.1"),
            "Faltan bibliotecas del sistema para ejecutar SnailXR (libfoo.so.1)"
        );
        assert_eq!(reason(es, "something new"), "something new");
        assert_eq!(reason(Language::English, "something new"), "something new");
        assert_eq!(sentence("something new"), "Something new.");
        assert_eq!(sentence(""), "");
    }

    #[test]
    fn the_time_running_reads_like_a_person_says_it() {
        let es = |s| since(Language::Spanish, s);
        assert_eq!(es(20), "En marcha desde hace menos de un minuto.");
        assert_eq!(es(60), "En marcha desde hace 1 minuto.");
        assert_eq!(es(42 * 60), "En marcha desde hace 42 minutos.");
        assert_eq!(es(3_600), "En marcha desde hace 1 hora.");
        assert_eq!(es(3_600 * 2 + 300), "En marcha desde hace 2 h 5 min.");
        assert_eq!(since(Language::English, 120), "Running for 2 minutes.");
    }

    #[test]
    fn our_own_server_on_its_ports_is_nothing_to_look_at() {
        let mut ports = samples::report().get("server_running").unwrap().clone();
        ports.status = Status::Warn;
        assert!(!worth_showing(&model(samples::waiting()), &ports));
        assert!(worth_showing(&model(samples::status("stopped")), &ports));
    }

    #[test]
    fn every_check_of_the_core_has_a_name_in_spanish() {
        let stopped = model(samples::status("stopped"));
        let source = include_str!("../../../crates/snail-hub-core/src/preflight.rs");
        let checks = source.split("#[cfg(test)]").next().unwrap();
        // `report.add("id", …)`, on one line or several.
        for piece in checks.split(".add(").skip(1) {
            let Some(id) = piece.split('"').nth(1) else {
                continue;
            };
            let id: &'static str = Box::leak(id.to_owned().into_boxed_str());
            let sample = Check {
                id,
                status: Status::Warn,
                message: "x".into(),
                fix: None,
                piece: None,
            };
            if worth_showing(&stopped, &sample) {
                assert_ne!(check(Language::Spanish, &sample).0, id, "no name for {id}");
            }
        }
    }
}
