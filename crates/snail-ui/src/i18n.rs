//! Menu strings in 36 languages.
//!
//! Every [`TextId`] is declared once here with its English (the default, D7)
//! and Spanish texts, so a missing one does not compile. The other languages
//! live in one file each (`i18n/fr.rs`): what a file does not have is shown in
//! English, so a new text does not need 34 translations the same day. Tests
//! list what is missing and check that the fonts have every character.
//!
//! A text may say where its figure goes with `{}` (see [`TextId::with`]).

mod af;
mod bg;
mod ca;
mod cs;
mod da;
mod de;
mod el;
mod et;
mod fi;
mod fil;
mod fr;
mod hr;
mod hu;
mod id;
mod it;
mod ja;
mod ko;
mod lt;
mod lv;
mod ms;
mod nb;
mod nl;
mod pl;
mod pt_br;
mod pt_pt;
mod ro;
mod ru;
mod sk;
mod sv;
mod tr;
mod uk;
mod vi;
mod zh_hans;
mod zh_hant;

/// Menu language.
///
/// In the order of the selector: by their own name, the Latin alphabet first.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Language {
    Afrikaans,
    Indonesian,
    Malay,
    Catalan,
    Czech,
    Danish,
    German,
    Estonian,
    #[default]
    English,
    Spanish,
    Filipino,
    French,
    Croatian,
    Italian,
    Latvian,
    Lithuanian,
    Hungarian,
    Dutch,
    Norwegian,
    Polish,
    PortugueseBrazil,
    PortuguesePortugal,
    Romanian,
    Slovak,
    Finnish,
    Swedish,
    Vietnamese,
    Turkish,
    Greek,
    Bulgarian,
    Russian,
    Ukrainian,
    Japanese,
    Korean,
    ChineseSimplified,
    ChineseTraditional,
}

impl Language {
    pub const ALL: [Self; 36] = [
        Self::Afrikaans,
        Self::Indonesian,
        Self::Malay,
        Self::Catalan,
        Self::Czech,
        Self::Danish,
        Self::German,
        Self::Estonian,
        Self::English,
        Self::Spanish,
        Self::Filipino,
        Self::French,
        Self::Croatian,
        Self::Italian,
        Self::Latvian,
        Self::Lithuanian,
        Self::Hungarian,
        Self::Dutch,
        Self::Norwegian,
        Self::Polish,
        Self::PortugueseBrazil,
        Self::PortuguesePortugal,
        Self::Romanian,
        Self::Slovak,
        Self::Finnish,
        Self::Swedish,
        Self::Vietnamese,
        Self::Turkish,
        Self::Greek,
        Self::Bulgarian,
        Self::Russian,
        Self::Ukrainian,
        Self::Japanese,
        Self::Korean,
        Self::ChineseSimplified,
        Self::ChineseTraditional,
    ];

    /// `first`, which is a whole sentence, and then `second`, which has no full stop.
    pub fn sentences(self, first: &str, second: &str) -> String {
        match self {
            Self::Japanese | Self::ChineseSimplified | Self::ChineseTraditional => {
                format!("{first}{second}。")
            }
            _ => format!("{first} {second}."),
        }
    }

    /// BCP 47 code, used in the settings files.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Afrikaans => "af",
            Self::Indonesian => "id",
            Self::Malay => "ms",
            Self::Catalan => "ca",
            Self::Czech => "cs",
            Self::Danish => "da",
            Self::German => "de",
            Self::Estonian => "et",
            Self::English => "en",
            Self::Spanish => "es",
            Self::Filipino => "fil",
            Self::French => "fr",
            Self::Croatian => "hr",
            Self::Italian => "it",
            Self::Latvian => "lv",
            Self::Lithuanian => "lt",
            Self::Hungarian => "hu",
            Self::Dutch => "nl",
            Self::Norwegian => "nb",
            Self::Polish => "pl",
            Self::PortugueseBrazil => "pt-BR",
            Self::PortuguesePortugal => "pt-PT",
            Self::Romanian => "ro",
            Self::Slovak => "sk",
            Self::Finnish => "fi",
            Self::Swedish => "sv",
            Self::Vietnamese => "vi",
            Self::Turkish => "tr",
            Self::Greek => "el",
            Self::Bulgarian => "bg",
            Self::Russian => "ru",
            Self::Ukrainian => "uk",
            Self::Japanese => "ja",
            Self::Korean => "ko",
            Self::ChineseSimplified => "zh-Hans",
            Self::ChineseTraditional => "zh-Hant",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|language| language.code() == code)
    }

    /// The language's own name, shown untranslated in the selector.
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::Afrikaans => "Afrikaans",
            Self::Indonesian => "Bahasa Indonesia",
            Self::Malay => "Bahasa Melayu",
            Self::Catalan => "Català",
            Self::Czech => "Čeština",
            Self::Danish => "Dansk",
            Self::German => "Deutsch",
            Self::Estonian => "Eesti",
            Self::English => "English",
            Self::Spanish => "Español",
            Self::Filipino => "Filipino",
            Self::French => "Français",
            Self::Croatian => "Hrvatski",
            Self::Italian => "Italiano",
            Self::Latvian => "Latviešu",
            Self::Lithuanian => "Lietuvių",
            Self::Hungarian => "Magyar",
            Self::Dutch => "Nederlands",
            Self::Norwegian => "Norsk bokmål",
            Self::Polish => "Polski",
            Self::PortugueseBrazil => "Português (Brasil)",
            Self::PortuguesePortugal => "Português (Portugal)",
            Self::Romanian => "Română",
            Self::Slovak => "Slovenčina",
            Self::Finnish => "Suomi",
            Self::Swedish => "Svenska",
            Self::Vietnamese => "Tiếng Việt",
            Self::Turkish => "Türkçe",
            Self::Greek => "Ελληνικά",
            Self::Bulgarian => "Български",
            Self::Russian => "Русский",
            Self::Ukrainian => "Українська",
            Self::Japanese => "日本語",
            Self::Korean => "한국어",
            Self::ChineseSimplified => "简体中文",
            Self::ChineseTraditional => "繁體中文",
        }
    }

    /// The language of one tag of the system, BCP 47 (`es-MX`, `zh-Hant-HK`)
    /// or POSIX (`pt_BR.UTF-8`, `sr_RS@latin`), if the menu speaks it.
    pub fn from_locale(tag: &str) -> Option<Self> {
        let tag = tag.trim().split(['.', '@']).next()?.to_ascii_lowercase();
        let mut parts = tag.split(['-', '_']);
        let primary = parts.next()?;
        let rest: Vec<&str> = parts.collect();
        let has = |part: &str| rest.contains(&part);
        Some(match primary {
            // Written in two scripts: the script says it, or else the place.
            "zh" => {
                let traditional = ["tw", "hk", "mo"].into_iter().any(has);
                if has("hant") || (traditional && !has("hans")) {
                    Self::ChineseTraditional
                } else {
                    Self::ChineseSimplified
                }
            }
            "yue" => Self::ChineseTraditional,
            // The African countries and Asia write as in Portugal.
            "pt" if rest.is_empty() || has("br") || has("419") => Self::PortugueseBrazil,
            "pt" => Self::PortuguesePortugal,
            "no" | "nn" => Self::Norwegian,
            "tl" => Self::Filipino,
            // The old code, which Java still gives.
            "in" => Self::Indonesian,
            other => return Self::from_code(other),
        })
    }

    /// The first language of a list the user made on their system, best first
    /// and separated by commas (Android) or colons (`LANGUAGE`), that the menu
    /// speaks.
    pub fn from_locales(tags: &str) -> Option<Self> {
        tags.split([',', ':']).find_map(Self::from_locale)
    }

    /// The language of a Unix session, from its environment.
    pub fn from_environment(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(&get)
            .find(|value| !value.is_empty())?;
        // As gettext: the list counts only when the session has a language.
        let name = locale.split('.').next().unwrap_or_default();
        if matches!(name, "C" | "POSIX") {
            return None;
        }
        get("LANGUAGE")
            .and_then(|list| Self::from_locales(&list))
            .or_else(|| Self::from_locale(&locale))
    }

    /// `text`, a word that starts with a capital, inside a sentence.
    pub fn mid_sentence(self, text: &str) -> String {
        match self {
            // Nouns keep their capital.
            Self::German => text.to_owned(),
            Self::Turkish => text.replace('İ', "i").replace('I', "ı").to_lowercase(),
            _ => text.to_lowercase(),
        }
    }
}

/// One language: some of the texts, in any order.
macro_rules! translation {
    ($($id:ident => $text:literal;)*) => {
        use super::TextId;

        /// The text of `id`, unless it is still to be translated.
        #[allow(unreachable_patterns, clippy::too_many_lines)]
        pub(super) const fn text(id: TextId) -> Option<&'static str> {
            match id {
                $(TextId::$id => Some($text),)*
                _ => None,
            }
        }
    };
}
use translation;

macro_rules! texts {
    ($($id:ident => $en:literal, $es:literal;)*) => {
        /// Identifier of a translatable menu string.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum TextId {
            $($id,)*
        }

        impl TextId {
            /// Every string, for coverage tests and tooling.
            pub const ALL: &'static [Self] = &[$(Self::$id,)*];

            const fn english(self) -> &'static str {
                match self { $(Self::$id => $en,)* }
            }

            const fn spanish(self) -> &'static str {
                match self { $(Self::$id => $es,)* }
            }
        }
    };
}

impl TextId {
    /// Text in `language`, or in English while it has no translation.
    pub const fn text(self, language: Language) -> &'static str {
        match self.translated(language) {
            Some(text) => text,
            None => self.english(),
        }
    }

    /// Text in `language`, if it has it.
    pub const fn translated(self, language: Language) -> Option<&'static str> {
        match language {
            Language::English => Some(self.english()),
            Language::Spanish => Some(self.spanish()),
            Language::Afrikaans => af::text(self),
            Language::Indonesian => id::text(self),
            Language::Malay => ms::text(self),
            Language::Catalan => ca::text(self),
            Language::Czech => cs::text(self),
            Language::Danish => da::text(self),
            Language::German => de::text(self),
            Language::Estonian => et::text(self),
            Language::Filipino => fil::text(self),
            Language::French => fr::text(self),
            Language::Croatian => hr::text(self),
            Language::Italian => it::text(self),
            Language::Latvian => lv::text(self),
            Language::Lithuanian => lt::text(self),
            Language::Hungarian => hu::text(self),
            Language::Dutch => nl::text(self),
            Language::Norwegian => nb::text(self),
            Language::Polish => pl::text(self),
            Language::PortugueseBrazil => pt_br::text(self),
            Language::PortuguesePortugal => pt_pt::text(self),
            Language::Romanian => ro::text(self),
            Language::Slovak => sk::text(self),
            Language::Finnish => fi::text(self),
            Language::Swedish => sv::text(self),
            Language::Vietnamese => vi::text(self),
            Language::Turkish => tr::text(self),
            Language::Greek => el::text(self),
            Language::Bulgarian => bg::text(self),
            Language::Russian => ru::text(self),
            Language::Ukrainian => uk::text(self),
            Language::Japanese => ja::text(self),
            Language::Korean => ko::text(self),
            Language::ChineseSimplified => zh_hans::text(self),
            Language::ChineseTraditional => zh_hant::text(self),
        }
    }

    /// Text in `language` with `value` in the place of its `{}`, or after it.
    pub fn with(self, language: Language, value: impl std::fmt::Display) -> String {
        let text = self.text(language);
        match text.split_once("{}") {
            Some((before, after)) => format!("{before}{value}{after}"),
            None => format!("{text} {value}"),
        }
    }
}

texts! {
    // Shell
    AppTitle => "SnailXR", "SnailXR";
    Close => "Close", "Cerrar";
    Back => "Back", "Atrás";
    Apply => "Apply", "Aplicar";
    Cancel => "Cancel", "Cancelar";
    On => "On", "Sí";
    Off => "Off", "No";
    Auto => "Auto", "Auto";
    HoldStickToOpen => "Hold the right stick for 1 s to open this menu", "Mantén el joystick derecho 1 s para abrir este menú";
    HoldStickToToggle => "Hold the right stick to open or close", "Mantén el joystick derecho: abrir/cerrar";

    // Pairing. Nothing here may promise that the PC is authenticated.
    StateNotPaired => "Not paired", "Sin emparejar";
    PairedWithPc => "Paired with this PC", "Emparejado con este PC";
    PairHint => "Pair this headset to use this PC", "Empareja el visor para usar este PC";
    PairNeededOpenMenu => "Not paired: hold the right stick for 1 s", "Sin emparejar: mantén el joystick derecho 1 s";
    PairExplain => "Press Pair and SnailXR on the PC will show a 4-digit code to type here.", "Pulsa Emparejar y SnailXR en el PC mostrará un código de 4 cifras para escribirlo aquí.";
    PairRejected => "The PC no longer accepts this headset. Pair it again.", "El PC ya no acepta este visor. Emparéjalo de nuevo.";
    PairExpired => "The code expired. Ask for a new one.", "El código caducó. Pide uno nuevo.";
    PairUnreachable => "No answer from the PC. Is SnailXR running there, and no other headset connected?", "El PC no responde. ¿Está SnailXR abierto y sin otro visor conectado?";
    PairRequesting => "Asking the PC for a code…", "Pidiendo un código al PC…";
    PairWrong => "Wrong code. Try again.", "Código incorrecto. Inténtalo otra vez.";
    PairChecking => "Checking the code…", "Comprobando el código…";
    PairLocked => "Too many wrong codes. Pairing is blocked for a moment.", "Demasiados códigos erróneos. El emparejamiento está bloqueado un momento.";
    TryAgainIn => "Try again in", "Reintenta en";
    PairDisabled => "Pairing is turned off after too many wrong codes. Restart SnailXR on the PC.", "El emparejamiento se desactivó tras demasiados códigos erróneos. Reinicia SnailXR en el PC.";
    PairDowngrade => "This PC was paired but now offers no pairing, so the headset will not connect. Update SnailXR on the PC, or forget this PC.", "Este PC estaba emparejado y ahora no ofrece emparejamiento, así que el visor no se conecta. Actualiza SnailXR en el PC u olvida este PC.";
    PairUntrusted => "This PC could not prove that it knows the pairing. Nothing was saved.", "Este PC no pudo demostrar que conoce el emparejamiento. No se ha guardado nada.";
    PairStorage => "The pairing data on the headset cannot be read or written.", "No se pueden leer o escribir los datos de emparejamiento del visor.";
    PairHostError => "The PC closed the connection during pairing. Check SnailXR on the PC.", "El PC cortó la conexión al emparejar. Revisa SnailXR en el PC.";
    Pair => "Pair", "Emparejar";
    PairAgain => "Pair again", "Reemparejar";
    Confirm => "Confirm", "Confirmar";
    ForgetPc => "Forget this PC", "Olvidar este PC";
    ForgetConfirm => "Yes, forget it", "Sí, olvidarlo";
    ResetPairing => "Reset pairing data", "Restablecer emparejamiento";
    TryAgain => "Try again", "Reintentar";
    OtherPcs => "Other PCs", "Otros PCs";

    // Tabs
    TabConnect => "Connect", "Conectar";
    TabStream => "Stream", "Stream";
    TabAudio => "Audio", "Audio";
    TabDisplay => "Display", "Pantalla";
    TabDesktop => "Desktop", "Escritorio";
    TabBody => "Body", "Cuerpo";
    TabStats => "Stats", "Estadísticas";
    TabConnection => "Connection", "Conexión";
    TabGeneral => "General", "General";
    // Drops of the «Rocío» menu (BUB-6); Desktop and Audio reuse their tabs.
    DropPc => "PC", "PC";
    DropImage => "Image", "Imagen";
    DropPulse => "Metrics", "Métricas";
    DropSettings => "Settings", "Ajustes";

    // Connect
    PcsOnNetwork => "PCs on your network", "PCs en tu red";
    NoPcsFound => "No PCs found yet. Start snail-server on your PC.", "Aún no hay PCs. Inicia snail-server en tu PC.";
    ManualIp => "Manual IP", "IP manual";
    UsbCable => "USB cable", "Cable USB";
    Connect => "Connect", "Conectar";
    Disconnect => "Disconnect", "Desconectar";
    LastServer => "Last server", "Último servidor";
    AutoConnect => "Connect at startup", "Conectar al iniciar";
    PairingTitle => "Pair with this PC", "Emparejar con este PC";
    PairingHint => "Type the code shown by SnailXR on the PC (terminal or notification).", "Escribe el código que muestra SnailXR en el PC (terminal o notificación).";

    // Connection states
    StateSearching => "Searching…", "Buscando…";
    StateConnecting => "Connecting…", "Conectando…";
    StateSyncingClock => "Syncing clock…", "Sincronizando reloj…";
    StateWaitingForStream => "Connected. Waiting for the PC to start a stream", "Conectado. Esperando a que el PC inicie el stream";
    StateWaitingShort => "Waiting for the PC's stream", "Esperando el stream del PC";
    StateStreaming => "Streaming", "Transmitiendo";
    StateCannotConnect => "Can't reach the PC", "No se puede conectar con el PC";
    StateRetrying => "Retrying…", "Reintentando…";
    StateStopped => "Disconnected", "Desconectado";
    NoServerConfigured => "No PC configured yet", "Aún no hay un PC configurado";
    NoServerHint => "Choose your PC from the list on Connect, or type its IP with Manual IP.", "Elige tu PC en la lista de Conectar, o escribe su IP con IP manual.";
    NotConnected => "Not connected", "Sin conexión";
    CurrentPc => "Current PC", "PC actual";
    Attempt => "Attempt", "Intento";
    ServerBusy => "In use by another headset", "En uso por otro visor";
    ServerIncompatible => "Incompatible version", "Versión incompatible";
    // PC and Pulse screens of the lens (HUD-6)
    PcConnectedShort => "Connected", "Conectado";
    PcAvailable => "Available", "Disponible";
    ServerBusyShort => "In use", "En uso";
    NoPc => "No PC", "Ningún PC";
    PickAPc => "Pick one on the right", "Elige uno a la derecha";
    PulseWaitsForVideo => "Metrics appear when video starts arriving from the PC.", "Las métricas aparecerán al recibir vídeo del PC.";
    EnterIp => "Type the PC's IP address", "Escribe la IP del PC";
    InvalidIp => "That is not a valid IPv4 address.", "No es una dirección IPv4 válida.";
    SettingsUnreadable => "snailxr_settings.conf could not be read, so defaults are in use and changes here are not saved.", "No se pudo leer snailxr_settings.conf: se usan los valores por defecto y los cambios de aquí no se guardan.";
    Protocol => "Protocol", "Protocolo";
    StateCompatibilityMode => "Compatibility mode: update SnailXR on the PC for all features", "Modo compatibilidad: actualiza SnailXR en el PC para tener todas las funciones";

    // Connection issues
    IssueServerNotRunning => "The PC refused the connection. Is snail-server running?", "El PC rechazó la conexión. ¿Está abierto snail-server?";
    IssueServerUnreachable => "The PC does not answer. Check its IP and that both devices are on the same network.", "El PC no responde. Revisa su IP y que ambos estén en la misma red.";
    IssueServerNotResponding => "The PC accepted the connection but did not finish the handshake.", "El PC aceptó la conexión pero no completó la negociación.";
    IssueProtocolUnsupported => "This PC uses an incompatible SnailXR version. Update the PC or the headset app.", "Este PC usa una versión de SnailXR incompatible. Actualiza el PC o la app del visor.";
    IssueConnectionLost => "Lost the connection to the PC.", "Se perdió la conexión con el PC.";
    IssueServerClosedSession => "The PC closed the session.", "El PC cerró la sesión.";

    // Stream
    QualityPreset => "Quality preset", "Calidad";
    PresetLow => "Low", "Baja";
    PresetMedium => "Medium", "Media";
    PresetHigh => "High", "Alta";
    PresetUltra => "Ultra", "Ultra";
    PresetCustom => "Custom", "Manual";
    ResolutionPerEye => "Resolution per eye", "Resolución por ojo";
    PerEye => "per eye", "por ojo";
    OfTheArea => "area", "del área";
    OnServerRestart => "On server restart", "Al reiniciar el servidor";
    OnReopen => "On reopen", "Al reabrir";
    WhatYouHear => "Volume", "Volumen";
    WhatYouSay => "Voice gain", "Ganancia de voz";
    RenderScale => "Render scale", "Escala de render";
    RefreshRate => "Refresh rate", "Frecuencia";
    Bitrate => "Bitrate", "Bitrate";
    AdaptiveBitrate => "Adaptive bitrate", "Bitrate adaptativo";
    DynamicResolution => "Dynamic resolution", "Resolución dinámica";
    AutoDrs => "Auto-DRS", "Auto-DRS";
    AutoDrsMayLowerQuality => "Auto-DRS on: may lower quality", "Auto-DRS activo: puede bajar calidad";
    Codec => "Codec", "Códec";
    Resampling => "Resampling", "Reescalado";
    Sharpness => "Sharpness", "Nitidez";
    Audio => "Audio", "Audio";
    AudioVolume => "Audio volume", "Volumen de audio";
    Microphone => "Microphone", "Micrófono";
    MicGain => "Microphone gain", "Ganancia de micrófono";
    AudioUnavailable => "This PC does not expose audio settings. Update snail-server on the PC.", "Este PC no expone ajustes de audio. Actualiza snail-server en el PC.";
    ErrorCorrection => "Error correction (FEC)", "Corrección de errores (FEC)";
    RestartsStream => "Restarts the stream", "Reinicia el stream";
    NotSupportedByPc => "Not supported by this PC", "Este PC no lo admite";
    Applying => "Applying…", "Aplicando…";
    Applied => "Applied", "Aplicado";
    ChangeRejected => "The PC rejected the change.", "El PC rechazó el cambio.";
    ChangeStale => "The PC's settings changed meanwhile. Try again.", "Los ajustes del PC cambiaron mientras tanto. Inténtalo de nuevo.";
    AppliesNextServerStart => "Applies when snail-server restarts", "Se aplica al reiniciar snail-server";
    AppliesNextAppStart => "Applies the next time SnailXR starts", "Se aplica la próxima vez que abras SnailXR";
    ConnectToChangeSettings => "Connect to a PC to change these settings.", "Conéctate a un PC para cambiar estos ajustes.";
    PcTooOldForSettings => "This PC's SnailXR cannot change settings from the headset. Update it on the PC.", "El SnailXR de este PC no permite cambiar ajustes desde el visor. Actualízalo en el PC.";
    LoadingSettings => "Reading the PC's settings…", "Leyendo los ajustes del PC…";

    // Display
    Optics => "Optics", "Óptica";
    OpticsNominal => "Nominal", "Nominal";
    OpticsHeadset => "Headset", "Visor";
    StatsOverlay => "Stats overlay", "Estadísticas en pantalla";
    StatsCompact => "Compact", "Compactas";
    StatsFull => "Full", "Completas";
    RefreshUnavailable => "This headset does not report its refresh rates.", "Este visor no informa de sus frecuencias.";
    DesktopVideo => "Desktop video", "Vídeo del escritorio";
    DesktopResolution => "Desktop resolution", "Resolución del escritorio";
    DesktopResolutionNative => "Native", "Nativa";
    DesktopBitrate => "Desktop bitrate", "Bitrate del escritorio";
    DesktopVideoHint => "Lower values use less network; the PC monitor keeps its resolution.", "Valores más bajos usan menos red; el monitor del PC no cambia su resolución.";

    // Body (estimated full-body trackers, BODY_V1)
    BodyTrackers => "Body trackers", "Trackers de cuerpo";
    BodyUnavailable => "This PC cannot estimate body trackers. Update snail-server on the PC.", "Este PC no puede estimar trackers de cuerpo. Actualiza snail-server en el PC.";
    BodyOffHint => "Turn the trackers on to calibrate them. Games see them as SteamVR trackers.", "Activa los trackers para calibrarlos. Los juegos los ven como trackers de SteamVR.";
    BodyCalibrated => "Calibrated", "Calibrado";
    BodyNotCalibrated => "Not calibrated", "Sin calibrar";
    BodyCalibrate => "Calibrate", "Calibrar";
    BodyCalibrateIn => "Calibrating in", "Calibrando en";
    BodyCalibrating => "Calibrating…", "Calibrando…";
    BodyCalibrateHint => "Stand straight, look ahead and let your arms hang.", "Ponte recto, mira al frente y deja caer los brazos.";
    BodyGestureHint => "Or hold both triggers and both grips for 3 s.", "O mantén los dos gatillos y los dos grips 3 s.";
    BodySetFloor => "Set floor", "Fijar suelo";
    BodyResetFeet => "Reset feet", "Recolocar pies";
    BodyHeight => "Height", "Altura";
    BodySmoothing => "Smoothing", "Suavizado";
    BodyStepLength => "Step length", "Longitud de paso";
    BodyPosture => "Posture", "Postura";
    PostureStanding => "Standing", "De pie";
    PostureCrouching => "Crouching", "Agachado";
    PostureSitting => "Sitting", "Sentado";
    PostureLying => "Lying down", "Tumbado";
    BodyCalibrationDone => "Calibrated. Now calibrate full body in your game.", "Calibrado. Ahora calibra el cuerpo completo en tu juego.";
    BodyCalibrationFailed => "Calibration failed: stand still, look ahead and try again.", "La calibración falló: quédate quieto, mira al frente e inténtalo de nuevo.";
    BodyFloorDone => "Floor set.", "Suelo fijado.";
    BodyFloorFailed => "Rest a controller on the floor or the bed and set the floor again.", "Apoya un mando en el suelo o en la cama y vuelve a fijar el suelo.";
    BodyFeetDone => "Feet reset.", "Pies recolocados.";
    BodyIsOff => "The body trackers are off.", "Los trackers de cuerpo están apagados.";
    BodyBusy => "The PC is busy. Try again.", "El PC está ocupado. Inténtalo de nuevo.";
    // «Tracking» bubble (tracking plan)
    Tracking => "Tracking", "Tracking";
    TrackingSource => "Source", "Fuente";
    TrackingOff => "Off", "Apagado";
    TrackingEstimated => "Estimated", "Estimado";
    TrackingSlimeVr => "SlimeVR", "SlimeVR";
    TrackingStandable => "Standable", "Standable";
    TrackingMeta => "Meta", "Meta";
    TrackingMetaHint => "Your headset estimates your body.", "Tu visor estima tu cuerpo.";
    TrackingAutoReal => "Use SlimeVR when trackers appear", "Usar SlimeVR al detectar trackers";
    TrackingOffHint => "Pick a source to give the game body trackers.", "Elige una fuente para dar trackers de cuerpo al juego.";
    TrackingStandableHint => "Managed from Standable on the PC.", "Se controla desde Standable en el PC.";
    TrackingTrackers => "Trackers", "Trackers";
    TrackingSitMode => "Sitting", "Sentado";
    TrackingSitAuto => "Auto", "Auto";
    TrackingSitAlways => "Always", "Siempre";
    TrackingSitNever => "Never", "Nunca";
    TrackingAuto => "auto", "auto";
    TrackingProportions => "Body proportions", "Proporciones";
    TrackingLinkDisabled => "SlimeVR is switched off on this PC.", "SlimeVR está desactivado en este PC.";
    TrackingLinkNoServer => "SlimeVR Server not found on the PC.", "No se encuentra SlimeVR Server en el PC.";
    TrackingLinkDriverOnly => "Trackers work. Resets need SlimeVR's window open.", "Los trackers funcionan. Los resets necesitan la ventana de SlimeVR abierta.";
    TrackingLinkConnected => "SlimeVR connected", "SlimeVR conectado";
    TrackingNoTrackers => "No physical trackers yet.", "Aún no hay trackers físicos.";
    TrackingResetYaw => "Yaw", "Yaw";
    TrackingResetFull => "Full", "Completo";
    TrackingResetMounting => "Mounting", "Montaje";
    TrackingResetting => "Resetting", "Reseteando";
    TrackingDelay => "Delay", "Retardo";
    TrackingPause => "Pause tracking", "Pausar seguimiento";
    TrackingGroupTorso => "Torso", "Torso";
    TrackingGroupLegs => "Legs", "Piernas";
    TrackingGroupArms => "Arms", "Brazos";
    TrackingGroupAdvanced => "Advanced", "Avanzado";
    TrackingResetProportions => "Reset all", "Restablecer todo";
    TrackingFromHeight => "From the height; the spine fills the rest.", "Según la altura; la columna toma el resto.";
    TrackingSlimeKeeps => "SlimeVR keeps them; its window shows the same.", "SlimeVR las guarda; su ventana muestra lo mismo.";
    TrackingDone => "Done.", "Hecho.";
    TrackingFailed => "That did not work. Try again.", "No funcionó. Inténtalo de nuevo.";
    TrackingUnavailable => "SlimeVR is not reachable.", "SlimeVR no responde.";
    TrackingUnsupported => "This SlimeVR version does not support that.", "Esta versión de SlimeVR no lo permite.";
    TrackingBusy => "Still working on the last request.", "Todavía con la petición anterior.";
    TrackingAutoSlimeVr => "Physical trackers detected: using SlimeVR.", "Trackers físicos detectados: usando SlimeVR.";
    PartHead => "Head", "Cabeza";
    PartNeck => "Neck", "Cuello";
    PartUpperChest => "Upper chest", "Pecho alto";
    PartChest => "Chest", "Pecho";
    PartWaist => "Waist", "Cintura";
    PartHip => "Hip", "Cadera";
    PartHipsWidth => "Hips width", "Ancho de cadera";
    PartUpperLeg => "Upper leg", "Muslo";
    PartLowerLeg => "Lower leg", "Pierna";
    PartFootLength => "Foot length", "Largo del pie";
    PartFootShift => "Foot shift", "Desplazamiento del pie";
    PartSkeletonOffset => "Skeleton offset", "Desplazamiento del esqueleto";
    PartShouldersDistance => "Shoulders distance", "Distancia de hombros";
    PartShouldersWidth => "Shoulders width", "Ancho de hombros";
    PartUpperArm => "Upper arm", "Brazo";
    PartLowerArm => "Lower arm", "Antebrazo";
    PartHandY => "Hand Y", "Mano Y";
    PartHandZ => "Hand Z", "Mano Z";
    PartElbowOffset => "Elbow offset", "Desplazamiento del codo";
    PartChestOffset => "Chest offset", "Desplazamiento del pecho";
    PartHipOffset => "Hip offset", "Desplazamiento de cadera";
    PartSpine => "Spine", "Columna";
    PartChestAlongSpine => "Chest height", "Altura del pecho";
    PartAnkleHeight => "Ankle height", "Altura del tobillo";
    PartShoulderDrop => "Shoulder drop", "Caída de hombros";
    PlaceNone => "Unassigned", "Sin asignar";
    PlaceHead => "Head", "Cabeza";
    PlaceNeck => "Neck", "Cuello";
    PlaceUpperChest => "Upper chest", "Pecho alto";
    PlaceChest => "Chest", "Pecho";
    PlaceWaist => "Waist", "Cintura";
    PlaceHip => "Hip", "Cadera";
    PlaceLeftUpperLeg => "L thigh", "Muslo izq.";
    PlaceRightUpperLeg => "R thigh", "Muslo der.";
    PlaceLeftLowerLeg => "L ankle", "Tobillo izq.";
    PlaceRightLowerLeg => "R ankle", "Tobillo der.";
    PlaceLeftFoot => "L foot", "Pie izq.";
    PlaceRightFoot => "R foot", "Pie der.";
    PlaceLeftUpperArm => "L upper arm", "Brazo izq.";
    PlaceRightUpperArm => "R upper arm", "Brazo der.";
    PlaceLeftLowerArm => "L forearm", "Antebrazo izq.";
    PlaceRightLowerArm => "R forearm", "Antebrazo der.";
    PlaceLeftHand => "L hand", "Mano izq.";
    PlaceRightHand => "R hand", "Mano der.";
    PlaceLeftShoulder => "L shoulder", "Hombro izq.";
    PlaceRightShoulder => "R shoulder", "Hombro der.";

    // Desktop
    Source => "Source", "Fuente";
    Monitor => "Monitor", "Monitor";
    Window => "Window", "Ventana";
    WindowMustBeVisible => "The window must be visible on its monitor to be captured.", "La ventana debe estar visible en su monitor para capturarla.";
    ScreenSize => "Size", "Tamaño";
    Distance => "Distance", "Distancia";
    Curvature => "Curvature", "Curvatura";
    CaptureRate => "Capture rate", "Frecuencia de captura";
    ScrollSpeed => "Scroll speed", "Velocidad de scroll";
    DominantHand => "Dominant hand", "Mano dominante";
    HandLeft => "Left", "Izquierda";
    HandRight => "Right", "Derecha";

    // Stats
    Latency => "Latency", "Latencia";
    FrameRate => "Frame rate", "Fotogramas por segundo";
    PacketLoss => "Packet loss", "Pérdida de paquetes";
    LateFrames => "Late frames", "Fotogramas tardíos";
    RoundTrip => "Network round trip", "Latencia de red";
    NoVideoYet => "No video yet", "Aún no hay vídeo";
    // Pulso drops and wave (HUD-5)
    MsOfLatency => "ms of latency", "ms de latencia";
    FramesPerSecondShort => "fps", "fps";
    RoundTripShort => "round trip", "ida y vuelta";
    LateShort => "late", "tardíos";
    LastFortyFiveSeconds => "Last 45 s", "Últimos 45 s";
    VideoSize => "Video size (both eyes)", "Tamaño del vídeo (ambos ojos)";

    // Desktop
    DesktopUnavailable => "This PC does not stream its desktop", "Este PC no transmite su escritorio";
    DesktopUnavailableHint => "It needs snail-server serve and snail-capture", "Necesita snail-server serve y snail-capture";
    DesktopNoMonitors => "No monitor yet: is snail-capture running?", "Sin monitor: ¿está snail-capture en marcha?";
    DesktopVrRunning => "A VR app is running; the desktop returns when it closes", "Hay una app VR abierta; el escritorio vuelve al cerrarla";
    CurvedScreen => "Curved screen", "Pantalla curva";
    Recenter => "Recenter screen", "Recentrar pantalla";
    ToggleVrDesktop => "Toggle in-VR desktop overlay", "Mostrar u ocultar escritorio en VR";
    ToggleVirtualKeyboard => "Toggle virtual keyboard", "Mostrar u ocultar teclado virtual";

    // General
    Language => "Language", "Idioma";
    MenuHoldTime => "Menu hold time", "Tiempo para abrir el menú";
    Appearance => "Appearance", "Apariencia";
    WatchShow => "Controller watch", "Reloj del mando";
    WatchOnLook => "When I look", "Al mirarlo";
    WatchAlways => "Always", "Siempre";
    WatchNever => "Never", "Nunca";
    WatchHand => "Watch hand", "Mano del reloj";
    ClockFormat => "Hour format", "Formato de hora";
    WatchHandAndFormat => "Hand and hour format", "Mano y formato de hora";
    ReduceMotion => "Reduce motion", "Reducir movimiento";
    ReduceMotionHelp => "Drops stop floating and bouncing", "Las gotas dejan de flotar y rebotar";
    TabBrightness => "Brightness", "Brillo";
    ControllerSafeguards => "Protect controllers when out of view", "Proteger mandos al perderlos de vista";
    ControllerSafeguardsHelp => "The hand stays put instead of flying off", "La mano se queda quieta en vez de salir volando";

    // «Streamers» bubble (RFC-0010)
    Streamers => "Streamers", "Streamers";
    ClipsTitle => "Save clips", "Guardar clips";
    ClipsHint => "Keeps the last moments of play in the PC's memory", "Guarda en la memoria del PC los últimos momentos de juego";
    ClipLength => "Clip length", "Duración del clip";
    ClipRecommended => "recommended", "recomendado";
    ClipRam => "PC memory", "Memoria del PC";
    ClipFolder => "~/Videos/SnailXR", "~/Vídeos/SnailXR";
    SaveClip => "Save clip", "Guardar clip";
    ClipShort => "Clip", "Clip";
    ClipSaving => "Saving…", "Guardando…";
    ClipSaved => "Saved", "Guardado";
    ClipFailed => "Could not save (see the PC)", "No se pudo guardar (mira el PC)";
    ClipEmpty => "Nothing recorded yet", "Aún no hay nada grabado";
    ClipBusy => "Still saving the previous clip", "Aún se guarda el clip anterior";
    ClipsOffStatus => "Clips are off", "Clips desactivados";
    ClipRecording => "Recording", "Grabando";
    ClipPaused => "Paused (no game image)", "En pausa (sin imagen del juego)";
    ClipQuality => "Quality", "Calidad";
    QualityNormal => "Normal", "Normal";
    QualityHigh => "High", "Alta";
    QualityMax => "Max", "Máx";
    ClipCodec => "Codec", "Códec";
    ClipMic => "Include my voice", "Incluir mi voz";
    MirrorTitle => "OBS mirror", "Espejo para OBS";
    MirrorWaiting => "Waiting for OBS", "Esperando a OBS";
    MirrorConnected => "OBS connected", "OBS conectado";
    MirrorOffStatus => "Only OBS can see it. Off.", "Solo OBS lo ve. Desactivado.";
    SpectatorResolution => "Resolution", "Resolución";
    SpectatorView => "View", "Vista";
    ViewEye => "Eye", "Ojo";
    MirrorHelp => "How do I add it to OBS?", "¿Cómo lo añado a OBS?";
    SpaceDragTitle => "Drag space", "Arrastrar espacio";
    SpaceDragHint => "Hold Menu and drag · double tap to reset", "Mantén Menú y arrastra · doble toque: volver";
    SpaceDragUnavailable => "Needs an updated PC server", "Requiere un servidor actualizado";
    MirrorHelpStep1 => "1. Install the plugin: tools/install_obs_plugin.sh", "1. Instala el plugin: tools/install_obs_plugin.sh";
    MirrorHelpStep2 => "2. In OBS: Sources, +, SnailXR (VR view)", "2. En OBS: Fuentes, +, SnailXR (vista VR)";
    MirrorHelpStep3 => "3. Turn the mirror on here", "3. Activa el espejo aquí";
    Unavailable => "not available", "no disponible";
    VrBrightness => "VR brightness", "Brillo de VR";
    VrBrightnessHelp => "World, monitor and keyboard", "Mundo, monitor y teclado";
    BrightnessKeepsMenu => "This menu and the watch keep their brightness, so you can always raise it again.", "Este menú y el reloj no se oscurecen, así que siempre puedes volver a subirlo.";
    ResetBrightness => "Reset", "Restablecer";
    Version => "Version", "Versión";

    // XSOverlay / WristXR redesign (OVERLAY_EX_V1)
    WatchLayout => "Watch face layout", "Diseño del reloj";
    WatchLayoutStandard => "Standard", "Estándar";
    WatchLayoutMusic => "Music", "Música";
    WatchLayoutRecording => "Recording", "Grabación";
    WatchLayoutCompact => "Compact", "Compacto";
    ToolbarWorld => "World", "Mundo";
    ToolbarHead => "Head", "Cabeza";
    ToolbarHand => "Hand", "Mano";
    ToolbarLocked => "Locked", "Bloqueado";
    ToolbarUnlocked => "Unlocked", "Libre";
    ToolbarCurved => "Curved", "Curvo";
    ToolbarFlat => "Flat", "Plano";
    ToolbarOpacity => "Opacity", "Opacidad";
    DesktopLoading => "Connecting screen...", "Conectando pantalla...";
    NoMediaPlaying => "Nothing playing on PC", "Sin reproducción en el PC";
    NotificationsTitle => "Notifications", "Notificaciones";
    NotificationsEmpty => "No new notifications", "Sin notificaciones nuevas";
    ClearAll => "Clear all", "Limpiar";
    ShareToVrc => "Share to VRC", "Compartir en VRC";
    KeyboardModePc => "PC Keys", "Teclas PC";
    KeyboardModeVrc => "VRC Chat", "Chat VRC";
    ChatboxPlaceholder => "Type message for VRChat...", "Escribe para VRChat...";
    ChatboxSend => "Send", "Enviar";
    ChatboxClear => "Clear", "Borrar";
    TrackersLabel => "FBT", "Trackers";
    VramLabel => "VRAM", "VRAM";
    ToolbarScreen => "Screen", "Pantalla";
    ToolbarRotate => "Rotate", "Rotar";
    ToolbarLock => "Lock", "Bloquear";
    ToolbarCurve => "Curve", "Curvar";
    ToolbarKeyboard => "Keyboard", "Teclado";
    ToolbarGamepad => "Gamepad", "Mando";
    ArpaGamepadMode => "Gamepad mode", "Modo mando";
    ArpaGamepadModeSub => "Quest pad as Xbox", "Mandos como Xbox";
    ArpaGamepadModeHelp => "Turns Touch controllers into an Xbox pad (thumb-rest: D-Pad/Start). Hold L3+R3 to toggle.", "Convierte los mandos en un mando Xbox (pulgar en reposo: cruceta/Start). Mantén L3+R3 para alternar.";
    GamepadModeOnTitle => "Gamepad mode on", "Modo mando activado";
    GamepadModeOnBody => "Hold L3 + R3 to exit. Thumb-rest: D-Pad & Start.", "Mantén L3 + R3 para salir. Pulgar en reposo: cruceta y Start.";
    GamepadModeOffTitle => "Gamepad mode off", "Modo mando desactivado";
    GamepadModeOffBody => "Controllers returned to VR mode.", "Los mandos volvieron al modo VR.";
    WatchHeadset => "Headset", "Visor";
    WatchCharging => "Charging", "Cargando";
    WatchMonitor => "Monitor", "Monitor";
    WatchMute => "MUTED", "MUDO";

    // «Arpa» menu (plan `ARPA_MENU_PLAN.md`). `…Sub` goes under the name of a
    // row (about 34 characters) and `…Help` at the foot of the menu (two
    // lines of about 60).
    ArpaPagePcs => "PCs", "PCs";
    ArpaPageLink => "Connection", "Conexión";
    ArpaPageStream => "Stream", "Stream";
    ArpaPageHeadset => "Headset", "Visor";
    ArpaPageCompositor => "Clarity", "Nitidez";
    ArpaPagePassthrough => "Room", "Entorno";
    ArpaRoomMix => "Environment mix", "Mezcla con el entorno";
    ArpaRoomMixSub => "Blend real world over the game", "Combina tu entorno real con el juego";
    ArpaRoomMixHelp => "Switched on from the watch or Control Center.", "Se ajusta desde el reloj o el centro de control.";
    ArpaRoomMode => "Mode", "Modo";
    ArpaRoomModeSub => "How the environment appears", "Cómo mostrar tu entorno real";
    ArpaRoomModeMix => "Mix", "Mezcla";
    ArpaRoomWindow => "Window", "Ventana";
    ArpaRoomModeWireframe => "Wireframe", "Wireframe";
    ArpaWireframeShow => "Show", "Mostrar";
    ArpaWireframeShowSub => "The whole room, or only what is near", "Todo el cuarto o solo lo cercano";
    ArpaWireframeShowHelp => "Nearby shows only what is within about a metre of your head, or close to your hands.", "Proximidad muestra solo lo que está a un metro de tu cabeza o cerca de tus manos.";
    ArpaWireframeAlways => "Always", "Siempre";
    ArpaWireframeNear => "Nearby", "Proximidad";
    ArpaWireframeEdge => "Intensity", "Intensidad";
    ArpaWireframeEdgeSub => "How bright the lines are", "Cuánto resaltan las líneas";
    ArpaWireframeEdgeHelp => "Shows your real room over the VR world, even with the lights off. It does not replace the headset's boundary.", "Muestra tu cuarto real sobre el mundo VR, incluso a oscuras. No sustituye al límite de seguridad del visor.";
    ArpaWireframeSquares => "Black squares", "Cuadros negros";
    ArpaWireframeSquaresSub => "At 0% only the lines show", "En 0% quedan solo las líneas";
    ArpaWireframeSquaresHelp => "The higher it is, the more it covers the VR world.", "Cuanto más alto, más tapa el mundo VR.";
    ArpaWireframeColor => "Colour", "Color";
    ArpaWireframeColorSub => "Of the lines", "De las líneas";
    ArpaWireframeColorCyan => "Cyan", "Cian";
    ArpaWireframeColorWhite => "White", "Blanco";
    ArpaWireframeColorAmber => "Amber", "Ámbar";
    ArpaWireframeColorGreen => "Green", "Verde";
    ArpaWireframeColorPink => "Pink", "Rosa";
    ArpaWireframeBg => "Camera background", "Fondo de cámara";
    ArpaWireframeBgSub => "Keep at 0% to see only the room shape", "Déjalo en 0% para ver solo la forma";
    ArpaWireframeBgHelp => "Adds a faint camera image behind the lines.", "Añade una imagen tenue de cámara detrás de las líneas.";
    ArpaWireframeLowLight => "Low-light boost", "Refuerzo poca luz";
    ArpaWireframeLowLightSub => "More contrast in dim rooms", "Más contraste con poca luz";
    ArpaWireframeLowLightHelp => "Clearer outlines in dim rooms. Quest 3 and 3S still need some light.", "Mejora los bordes con poca luz. Quest 3 y 3S necesitan algo de luz.";
    ArpaWindowWidth => "Width", "Ancho";
    ArpaWindowDistance => "Distance", "Distancia";
    ArpaWindowHeight => "Height", "Altura";
    ArpaWindowSub => "Of the environment window", "Ajuste de la ventana de entorno";
    ArpaWindowHelp => "It stays where you look as the watch closes.", "Se queda donde miras al cerrar el reloj.";
    ArpaFilter => "Headset sharpening", "Realce del visor";
    ArpaFilterSub => "Extra crispness, for games", "Nitidez extra, para juegos";
    ArpaFilterHelp => "The headset sharpens the game's picture as it shows it. It adds to the PC sharpness.", "El visor realza la imagen del juego al mostrarla. Se suma a la nitidez del PC.";
    ArpaFilterDouble => "Dual sharpening active: lower PC sharpness", "Realce doble activo: baja la nitidez del PC";
    ArpaSinglePass => "Direct picture", "Imagen directa";
    ArpaSinglePassSub => "One step less in the headset", "Un paso menos en el visor";
    ArpaSinglePassHelp => "Draws the PC's picture without an extra copy, so the headset works less. It should look the same. Paused while glass blur or SSW need the copy.", "Dibuja la imagen del PC sin una copia extra, así el visor trabaja menos. Debería verse igual. Se pausa cuando el cristal o SSW necesitan la copia.";
    ArpaColorSpace => "Panel colors", "Color del panel";
    ArpaColorSpaceSub => "How colors are read", "Cómo se leen los colores";
    ArpaColorSpaceHelp => "Also for the monitor. «Rec.709» is what the PC encodes. Going back to «Auto» applies when SnailXR reopens.", "También en el monitor. «Rec.709» es lo que codifica el PC. Volver a «Auto» se aplica al reabrir SnailXR.";
    ArpaColorSpaceAuto => "Auto", "Auto";
    ArpaColorSpaceRaw => "Direct", "Directo";
    ArpaPageScreen => "Screen", "Pantalla";
    ArpaPageVideo => "Video", "Vídeo";
    ArpaPageKeyboard => "Keyboard", "Teclado";
    ArpaDwell => "Point to type", "Apuntar para teclear";
    ArpaDwellSub => "Rest the laser to press", "Láser quieto para pulsar";
    ArpaDwellHelp => "The pencil next to VRC Chat does the same. Enter, modifiers and the top bar wait about three times longer.", "El lápiz junto a VRC Chat hace lo mismo. Enter, modificadoras y la barra superior esperan unas tres veces más.";
    ArpaDwellDelay => "Typing delay", "Tiempo para teclear";
    ArpaDwellDelaySub => "Rest time before a key", "Reposo antes de pulsar";
    ArpaDwellDelayHelp => "Shorter types faster but misses more. A ring on the key shows the wait.", "Menos tiempo teclea más rápido pero se equivoca más. Un anillo en la tecla muestra la espera.";
    ArpaPageSource => "Source", "Fuente";
    ArpaPageBody => "Body", "Cuerpo";
    ArpaProfile => "Profile", "Perfil";
    ArpaProfileSub => "How you play", "Cómo juegas";
    ArpaProfileStanding => "Standing", "Parado";
    ArpaProfileSeated => "Seated", "Sentado";
    ArpaProfileHelp => "Each profile keeps its own floor. Use «Seated» to sit or lie on a bed.", "Cada perfil guarda su propio suelo. Usa «Sentado» para sentarte o acostarte en la cama.";
    ArpaBodyParts => "Body measures", "Medidas del cuerpo";
    ArpaBodyPartsSub => "Choose a part", "Elige una parte";
    ArpaBodyPartsHelp => "Choose a part to see its measures and adjust them.", "Elige una parte para ver sus medidas y ajustarlas.";
    ArpaPartTorsoSub => "Height, neck and chest", "Altura, cuello y pecho";
    ArpaPartLegsSub => "Hips, legs and feet", "Caderas, piernas y pies";
    ArpaPartArmsSub => "Shoulders and arms", "Hombros y brazos";
    ArpaPageStability => "Stability", "Estabilidad";
    ArpaPageCalibrate => "Set up", "Ajustar";
    ArpaPageResets => "Resets", "Reinicios";
    ArpaPageOffsets => "Offsets", "Ajustes";
    ArpaPageHands => "Hands", "Manos";
    ArpaPageClips => "Clips", "Clips";
    ArpaPageObs => "OBS", "OBS";
    ArpaPageQuality => "Quality", "Calidad";
    ArpaPageWatch => "Watch", "Reloj";
    ArpaPageMenu => "Menu", "Menú";
    ArpaKeyTrigger => "Trigger", "Gatillo";
    ArpaKeyStick => "Press left stick", "Pulsar joystick izq.";
    ArpaLegendPress => "press", "pulsar";
    ArpaLegendUndo => "undo", "deshacer";
    ArpaLegendColor => "color", "color";
    ArpaLegendClose => "close", "cerrar";
    ArpaUndo => "Undo", "Deshacer";
    ArpaBackTo => "Back to", "Volver a";
    ArpaOn => "On", "Activado";
    ArpaOff => "Off", "Apagado";
    ArpaNoPc => "No PC", "Sin PC";
    ArpaWorking => "One moment…", "Un momento…";
    ArpaShowHide => "Show or hide", "Mostrar u ocultar";
    ArpaOpenPad => "Enter IP", "Introducir IP";
    ArpaSearchingSub => "On your network", "En tu red";
    ArpaPcHereHelp => "The PC that is sending the picture.", "El PC que está enviando la imagen.";
    ArpaPcPickHelp => "Press to connect to this PC.", "Púlsalo para conectarte a este PC.";
    ArpaPcSwitchHelp => "Press to move to this PC. The current one is disconnected.", "Púlsalo para pasarte a este PC. El actual se desconecta.";
    ArpaPcOldHelp => "Update SnailXR on that PC and it can be used again.", "Actualiza SnailXR en ese PC y podrás volver a usarlo.";
    ArpaPcOldLabel => "Can't be used", "No se puede usar";
    ArpaMorePcs => "More", "Ver más";
    ArpaMorePcsHelp => "Shows the next PCs found on your network.", "Enseña los siguientes PCs encontrados en tu red.";
    ArpaDisconnectHelp => "Cuts the connection with this PC.", "Corta la conexión con este PC.";
    ArpaReconnectHelp => "Connects to the last PC you used.", "Conecta con el último PC que usaste.";
    ArpaNoPcHelp => "Choose a PC on the first page.", "Elige un PC en la primera página.";
    ArpaAutoConnectSub => "To the last PC you used", "Con el último PC usado";
    ArpaAutoConnectHelp => "Opening SnailXR goes straight in, without this list.", "Al abrir SnailXR entra directo, sin pasar por esta lista.";
    ArpaManualIpSub => "If your PC is not listed", "Si tu PC no sale en la lista";
    ArpaManualIpHelp => "Opens a number pad to type the PC's address.", "Abre un teclado para escribir la dirección del PC.";
    ArpaUsbSub => "With the app open on the PC", "Con la app abierta en el PC";
    ArpaUsbHelp => "Connects through the cable. The PC app prepares it; USB debugging must be allowed.", "Conecta por el cable. La app del PC lo prepara; hay que permitir la depuración USB.";
    ArpaPairing => "Pairing", "Emparejamiento";
    ArpaForgetLabel => "Forget", "Olvidar";
    ArpaForgetHelp => "Deletes the pairing. To use this PC again you will have to pair it once more.", "Borra el emparejamiento. Para volver a usar este PC tendrás que emparejarlo otra vez.";
    ArpaPairHelp => "Shows a code on the PC to type here.", "Muestra un código en el PC para escribirlo aquí.";
    ArpaCustom => "Custom", "Manual";
    ArpaQualityHelp => "Changes resolution and bitrate together.", "Cambia a la vez la resolución y el bitrate.";
    ArpaBitrateSub => "Higher compression sharpness", "Mayor nitidez de compresión";
    ArpaBitrateHelp => "Raise it if you notice compression when turning. Lower it if it stutters.", "Súbelo si notas compresión al girar la cabeza. Bájalo si hay cortes.";
    ArpaScaleSub => "Game rendering resolution", "Resolución interna del juego";
    ArpaScaleHelp => "Has the largest impact on your graphics card.", "Es lo que más carga exige a la tarjeta gráfica.";
    ArpaScaleAutoHelp => "Auto-DRS chooses it. Turn it off in the row below to set it.", "La elige Auto-DRS. Para cambiarla, apágalo en la fila de abajo.";
    ArpaSharpnessSub => "FidelityFX CAS, before encoding", "FidelityFX CAS, antes de codificar";
    ArpaSharpnessHelp => "Enhances fine detail in games, as SteamVR does. Too high may cause halos.", "Realza el detalle en los juegos, como en SteamVR. Muy alta puede crear halos.";
    ArpaAdaptiveSub => "Drops only if the network fails", "Baja solo si la red falla";
    ArpaAdaptiveHelp => "Avoids cuts, even if the picture loses detail for a moment.", "Evita los cortes, aunque la imagen pierda detalle un momento.";
    ArpaRefreshSub => "Refresh rate", "Frecuencia de refresco";
    ArpaRefreshHelp => "Higher looks smoother, though the PC has less time per frame.", "Más alta se ve más fluida, pero el PC tiene menos tiempo por fotograma.";
    ArpaOpticsHelp => "«Headset» uses the real measures of your lenses. It applies the next time you open SnailXR.", "«Visor» usa las medidas reales de tus lentes. Se aplica la próxima vez que abras SnailXR.";
    Foveation => "Foveated video", "Vídeo foveado";
    ArpaFoveationSub => "More detail in the center", "Más detalle en el centro";
    ArpaFoveationHelp => "The higher, the more detail moves from the edges to the center. 0 % is off. Not used on desktop.", "Cuanto más alto, más detalle pasa de los bordes al centro. 0 % es apagado. No aplica al escritorio.";
    ResampleNormal => "Normal", "Normal";
    ArpaResampleSub => "HSAA smooths the edges", "HSAA alisa los bordes";
    ArpaResampleHelp => "HSAA rebuilds each picture from several frames. The PC works more. Needs a render scale of 100 % or less.", "HSAA reconstruye cada imagen con varios fotogramas. El PC trabaja más. Necesita una escala de render de 100 % o menos.";
    ArpaCodecHelp => "«Auto» picks the best codec supported by your GPU and headset.", "«Auto» elige el mejor códec compatible con tu gráfica y el visor.";
    TenBitColor => "10-bit color", "Color de 10 bits";
    TenBitOffSub => "Smoother gradients", "Degradados más suaves";
    TenBitActive => "Active: 10-bit video", "Activo: vídeo de 10 bits";
    TenBitInactive => "No effect: still 8 bits", "Sin efecto: sigue en 8 bits";
    ArpaTenBitHelp => "Fewer bands in skies, fog and dark areas. Needs HEVC or AV1.", "Menos bandas en cielos, niebla y zonas oscuras. Necesita HEVC o AV1.";
    ArpaDrsSub => "Adjusts resolution automatically", "Ajusta resolución automáticamente";
    ArpaDrsHelp => "Lowers resolution when the GPU saturates to keep motion smooth.", "Reduce la resolución si la GPU se satura para mantener fluidez.";
    ArpaInVr => "Screen in VR", "Pantalla en VR";
    ArpaInVrSub => "Your monitor inside VR", "Tu monitor dentro de VR";
    ArpaInVrHelp => "Closes this menu and shows or hides the screen. A tap on Menu does it too.", "Cierra este menú y muestra u oculta la pantalla. También con un toque a Menú.";
    ArpaSizeSub => "Width of the screen", "Ancho de la pantalla";
    ArpaDesktopShapeHelp => "For the screen you see when no VR game is open.", "Para la pantalla que ves cuando no hay un juego de VR abierto.";
    ArpaDistanceSub => "From you to the screen", "Distancia hasta la pantalla";
    ArpaDistanceHelp => "If the text tires your eyes, bring it closer before making it bigger.", "Si el texto te cansa la vista, acércala antes que agrandarla.";
    ArpaCurvedSub => "Wraps around your view", "Envuelve tu campo de visión";
    ArpaCurvedHelp => "Edges read as cleanly as the center.", "Los bordes se leen igual que el centro.";
    ArpaRecenter => "Recenter", "Recentrar";
    ArpaPageControllers => "Controllers", "Mandos";
    ArpaTour => "Controller guide", "Guía de mandos";
    ArpaTourSub => "7 functions, 1 minute", "7 funciones, 1 minuto";
    ArpaTourHelp => "Shows each gesture for you to repeat. A skips it.", "Muestra cada gesto para que lo repitas. A lo omite.";
    ArpaTourStart => "Start", "Empezar";
    ArpaRecenterSub => "Brings it to where you look", "La trae adonde miras";
    ArpaRecenterHelp => "It also works lying down.", "Sirve también tumbado.";
    ArpaMonitorSub => "Monitor shown in VR", "Monitor mostrado en VR";
    ArpaMonitorHelp => "Chooses which PC monitor is streamed.", "Elige qué monitor del PC se envía.";
    ArpaDeskResolutionSub => "Desktop stream resolution", "Resolución del escritorio en VR";
    ArpaDeskBitrateSub => "Separate from VR game", "Independiente del juego";
    ArpaDeskBitrateHelp => "Text needs little bandwidth. Raise it to watch videos.", "Para leer basta con poco. Súbelo para ver vídeos.";
    ArpaKeyboardSub => "Floating below the PC screen", "Bajo la pantalla del PC";
    ArpaKeyboardHelp => "Closes this menu so you can use it.", "Cierra este menú para que puedas usarlo.";
    ArpaAudioSub => "Streams PC sound to headset", "Reproduce el sonido del PC";
    ArpaAudioHelp => "Brings game and desktop audio to the headset.", "Trae el sonido del juego y del escritorio al visor.";
    ArpaVolumeSub => "Audio level in headset", "Nivel de sonido en el visor";
    ArpaVolumeHelp => "Combines with the headset's own volume.", "Se combina con el volumen propio del visor.";
    ArpaMicSub => "Headset mic sent to PC", "Micrófono del visor hacia el PC";
    ArpaMicHelp => "Sends your voice to the PC like a standard microphone.", "Lleva tu voz al PC como un micrófono normal.";
    ArpaGainSub => "Microphone input level", "Nivel de entrada del micrófono";
    ArpaGainHelp => "Raise it if you sound quiet. Too high may clip.", "Súbela si te oyen bajo. Muy alta puede saturar.";
    ArpaLatencySub => "Ideal under 60 ms", "Ideal por debajo de 60 ms";
    ArpaLatencyHelp => "Time from your movement until it appears on screen.", "Tiempo desde que te mueves hasta que se refleja en pantalla.";
    ArpaFrames => "Frames (FPS)", "Fotogramas (FPS)";
    ArpaFramesSub => "Steady near your refresh rate", "Estable cerca de tu frecuencia";
    ArpaFramesHelp => "If they drop, the PC is overloaded or the network loses packets.", "Si bajan, el PC está saturado o la red pierde paquetes.";
    ArpaRoundTrip => "Network latency", "Latencia de red";
    ArpaRoundTripSub => "Ideal under 12 ms", "Ideal por debajo de 12 ms";
    ArpaRoundTripHelp => "Network between headset and PC. If high, move closer to the router.", "Red entre el visor y el PC. Si sube, acércate al router.";
    ArpaLate => "Late frames", "Fotogramas tardíos";
    ArpaLateSub => "Over the last 45 seconds", "En los últimos 45 segundos";
    ArpaLateHelp => "Frames that arrived too late and were dropped.", "Fotogramas que llegaron tarde y se descartaron.";
    ArpaReceived => "Video signal", "Señal de vídeo";
    ArpaReceivedSub => "Active resolution and codec", "Resolución y códec activos";
    ArpaReceivedHelp => "Resolution and codec received by your headset.", "Tamaño y códec del vídeo que recibe tu visor.";
    ArpaSourceSub => "Trackers for the game", "Trackers para el juego";
    ArpaSourceHelp => "«Estimated» and «Meta» work out legs and hips without physical trackers.", "«Estimado» y «Meta» calculan piernas y cadera sin trackers físicos.";
    ArpaAutoReal => "Switch to SlimeVR", "Pasar a SlimeVR";
    ArpaAutoRealSub => "When trackers appear", "Al detectar trackers";
    ArpaAutoRealHelp => "Changes source as soon as you turn physical trackers on.", "Cambia de fuente en cuanto enciendes los trackers físicos.";
    ArpaSetSub => "Active points in game", "Puntos activos en el juego";
    ArpaSetHelp => "Three: hip and feet. Six adds the knees and the chest. Eight, the elbows.", "Tres: cadera y pies. Seis añade rodillas y pecho. Ocho, los codos.";
    MetaSupervisor => "Supervisor", "Supervisor";
    MetaSupervisorStable => "Stable", "Estable";
    MetaSupervisorBalanced => "Balanced", "Medio";
    MetaSupervisorFast => "Fast", "Rápido";
    ArpaMetaSupervisorSub => "Stops odd jumps", "Frena saltos raros";
    ArpaMetaSupervisorHelp => "A tracker that jumps stays at its last good position.", "Si un tracker salta, se queda en su última posición buena.";
    ArpaMetaReset => "Reset calibration", "Reiniciar calibración";
    ArpaMetaResetAction => "Reset", "Reiniciar";
    ArpaMetaResetSub => "Clears Meta body calibration", "Borra la calibración corporal de Meta";
    ArpaMetaResetHelp => "Forgets the headset runtime's current body calibration so it measures again.", "Olvida la calibración actual del cuerpo en el visor para medirlo de nuevo.";
    TrackingPico => "PICO", "PICO";
    ArpaPicoCalibrate => "Calibrate trackers", "Calibrar los trackers";
    ArpaPicoCalibrateAction => "Open", "Abrir";
    ArpaPicoCalibrateSub => "Opens the PICO calibration", "Abre la calibración de PICO";
    ArpaPicoCalibrateHelp => "PICO measures you again with its Motion Trackers on. Then come back here.", "PICO te mide otra vez con sus Motion Trackers puestos. Luego vuelve aquí.";
    ArpaPicoWaiting => "No body yet. Put on and calibrate your PICO Motion Trackers, or use «Estimated».", "Aún no hay cuerpo. Ponte y calibra tus PICO Motion Trackers, o usa «Estimado».";
    LegLock => "Lock legs", "Bloquear piernas";
    LegLockLying => "Lying down", "Al tumbarme";
    LegLockAlways => "Always", "Siempre";
    ArpaLegLockSub => "Stops hip and leg drift", "Frena la deriva de cadera y piernas";
    ArpaLegLockHelp => "«Lying down»: roll over and they follow. «Always»: locked until you move away.", "«Al tumbarme»: si te giras, te siguen. «Siempre»: fijas hasta que te desplazas.";
    ArpaMetaState => "Status", "Estado";
    ArpaMetaTrackersSub => "Trackers from your headset", "Trackers que da tu visor";
    ArpaMetaWaiting => "No body yet. Check the body tracking permission on your headset.", "Aún no hay cuerpo. Revisa el permiso de seguimiento corporal del visor.";
    ArpaTrackersSub => "Detected by SlimeVR", "Detectados por SlimeVR";
    ArpaTrackersDriver => "Resets require SlimeVR open", "Los reinicios requieren abrir SlimeVR";
    ArpaPauseSub => "Freezes body position", "Mantiene el cuerpo fijo";
    ArpaPauseHelp => "Useful when adjusting or putting on trackers.", "Útil para mover o colocarte los trackers.";
    ArpaCalibrateName => "Calibrate body", "Calibrar el cuerpo";
    ArpaCalibrateSub => "Takes 3 seconds", "Tarda 3 segundos";
    ArpaStill => "Hold still", "No te muevas";
    ArpaFloor => "Floor height", "Altura del suelo";
    ArpaFloorSub => "Rest a controller on the floor", "Deja un mando en el suelo";
    ArpaFloorSeatedSub => "Rest a controller on the bed", "Deja un mando sobre la cama";
    ArpaFloorHelp => "Measures with the lower controller and keeps the height in the chosen profile.", "Mide con el mando que esté más abajo y guarda la altura en el perfil elegido.";
    ArpaFeetSub => "If feet drifted behind", "Si los pies se quedaron atrás";
    ArpaFeetHelp => "Centers your feet beneath you again.", "Vuelve a colocar los pies debajo de ti.";
    ArpaFeetLabel => "Reset", "Recolocar";
    ArpaFloorLabel => "Measure", "Medir";
    ArpaSmoothingSub => "Less jitter, slightly softer", "Menos temblor, algo más suave";
    ArpaSmoothingHelp => "Raise if legs jitter. Lower if response feels delayed.", "Súbelo si las piernas tiemblan. Bájalo si responden tarde.";
    ArpaStepSub => "When walking", "Al caminar";
    ArpaStepHelp => "Raise if steps look too short.", "Súbela si los pasos se ven cortos.";
    ArpaYaw => "Yaw reset", "Reinicio de giro";
    ArpaYawSub => "If body rotation drifted", "Si el cuerpo está girado";
    ArpaYawHelp => "Look straight ahead and hold still until done.", "Mira al frente y no te muevas hasta terminar.";
    ArpaFull => "Full reset", "Reinicio completo";
    ArpaFullSub => "When putting trackers on", "Al ponerte los trackers";
    ArpaFullHelp => "Stand straight, look ahead and relax your arms.", "Ponte recto, mira al frente y deja caer los brazos.";
    ArpaMounting => "Mounting", "Montaje";
    ArpaMountingSub => "If knees bend the wrong way", "Si las piernas doblan al revés";
    ArpaMountingHelp => "After a full reset: squat like a skier and hold still.", "Tras un reinicio completo: flexiona las rodillas como un esquiador y no te muevas.";
    ArpaResetLabel => "Start", "Empezar";
    ArpaDelaySub => "Before each reset", "Antes de cada reinicio";
    ArpaDelayHelp => "Time to get into position after pressing.", "Tiempo para colocarte después de pulsar.";
    ArpaHeightSub => "«Auto» measures when calibrating", "«Auto» la mide al calibrar";
    ArpaHeightHelp => "Your height without shoes; proportions derive from it.", "Tu altura sin zapatos; de ella salen las proporciones.";
    ArpaHeightHeadsetSub => "«Auto»: the headset measures you", "«Auto»: te mide el visor";
    ArpaHeightHeadsetHelp => "Suggested to the headset's body tracking. «Auto» returns to its own estimate.", "Se sugiere al seguimiento corporal del visor. «Auto» devuelve la medida del visor.";
    ArpaFromHeight => "From your height", "Según tu altura";
    ArpaByHand => "Manual", "Ajuste manual";
    ArpaPartHelp => "Only adjust if proportions do not match.", "Cámbiala solo si no coincide con tu cuerpo.";
    ArpaPartReadHelp => "Computed from your height and other segments.", "Calculada a partir del resto de medidas.";
    ArpaResetMeasures => "Body proportions", "Proporciones del cuerpo";
    ArpaResetMeasuresSub => "Restore defaults", "Restaurar valores iniciales";
    ArpaResetMeasuresHelp => "Clears manual adjustments.", "Descarta los ajustes hechos a mano.";
    ArpaClipsSub => "Buffered in PC memory", "En la memoria del PC";
    ArpaClipsHelp => "Keeps recent gameplay in memory so you can save clips.", "Guarda los últimos momentos de juego para poder exportarlos.";
    ArpaLengthSub => "Duration of each clip", "Duración de cada clip";
    ArpaLengthHelp => "Longer clips use more PC memory.", "Cuanto más largo, más memoria RAM usa en el PC.";
    ArpaSaveName => "Save now", "Guardar ahora";
    ArpaSaveHelp => "Saves what just happened.", "Guarda lo que acaba de pasar.";
    ArpaVoiceSub => "Include mic in clips", "Incluir micrófono en clips";
    ArpaVoiceHelp => "Adds your voice track to saved clips.", "Añade tu micrófono al audio del clip.";
    ArpaBuffer => "Buffered", "Grabado";
    ArpaBufferHelp => "Duration currently ready in buffer to save immediately.", "Duración lista en búfer para guardar de inmediato.";
    ArpaClipQualitySub => "Saved clip quality", "Calidad del vídeo guardado";
    ArpaClipQualityHelp => "Does not affect headset image quality.", "No afecta a lo que ves en el visor.";
    ArpaClipCodecHelp => "H.264 plays everywhere. HEVC and AV1 use less storage.", "H.264 es universal. HEVC y AV1 ocupan menos espacio.";
    ArpaMirrorSub => "Private output for OBS", "Salida privada para OBS";
    ArpaMirrorHelp => "Sends the VR view cleanly to OBS on this PC.", "Envía la vista del juego limpia a OBS en este PC.";
    ArpaMirrorSizeSub => "Output height", "Alto de la imagen";
    ArpaMirrorSizeHelp => "Resolution sent to OBS. Headset stays unchanged.", "Resolución recibida en OBS. El visor no cambia.";
    ArpaMirrorViewSub => "Framing in OBS", "Encuadre en OBS";
    ArpaMirrorViewHelp => "16:9 fills a widescreen frame. «Eye» shows the raw full eye.", "16:9 llena un vídeo estándar. «Ojo» muestra la captura entera de un ojo.";
    ArpaObsHelp => "On PC: install the OBS plugin in SnailXR and add the «SnailXR (VR view)» source.", "En el PC: instala el plugin en SnailXR y añade en OBS la fuente «SnailXR (vista VR)».";
    ArpaHoldName => "Right stick hold time", "Mantener joystick derecho";
    ArpaHoldSub => "To open Settings", "Para abrir este menú";
    ArpaHoldHelp => "Shorter feels quicker. Longer prevents accidental opens.", "Más corto es más rápido. Más largo evita abrirlo sin querer.";
    ArpaLanguageSub => "Interface language", "Idioma de la interfaz";
    ArpaLanguageHelp => "Applies immediately.", "Cambia al instante.";
    LanguageAuto => "Automatic", "Automático";
    LanguageAutoSub => "Your headset: {}", "Tu visor: {}";
    ArpaSafeguards => "Protect controllers", "Proteger mandos";
    ArpaSafeguardsSub => "When tracking is lost", "Al perderlos de vista";
    ArpaSafeguardsHelp => "Keeps hands steady instead of drifting away.", "Mantiene la mano quieta en lugar de salir flotando.";
    ArpaSpaceSub => "Hold Menu and drag", "Mantén Menú y mueve la mano";
    ArpaSpaceHelp => "Shifts the playspace with you. Double tap resets.", "Mueve el espacio contigo. Un doble toque lo devuelve a su sitio.";
    ArpaWatchSub => "Time, battery and alerts", "Hora, batería y avisos";
    ArpaWatchHelp => "«When I look» shows the watch when turning your wrist.", "Con «Al mirarlo» aparece al girar la muñeca.";
    ArpaWatchHandSub => "Wrist placement", "Muñeca donde lo llevas";
    ArpaWatchHandHelp => "The pointer ray uses the opposite hand.", "El láser para controlarlo sale de la otra mano.";
    ArpaClockSub => "12 or 24-hour format", "Formato de 12 o 24 horas";
    ArpaWatchLayoutSub => "Compact watch style", "Estilo del reloj compacto";
    ArpaWatchLayoutHelp => "Standard shows date & quick actions; Music adds controls; Recording adds Clip; Compact is round.", "Estándar añade fecha; Música controles; Grabación integra Clip; Compacto es redondo.";
    ArpaColorSub => "Whole menu style", "Estilo de la interfaz";
    ArpaColorHelp => "Pressing the left stick cycles appearance.", "Pulsar el joystick izquierdo cambia al siguiente.";
    ArpaColorNacre => "Nacre", "Nácar";
    ArpaColorDew => "Dew", "Rocío";
    ArpaColorBlue => "Blue", "Azul";
    ArpaColorRed => "Red", "Rojo";
    ArpaColorSilver => "Silver", "Plata";
    ArpaHaptics => "Haptics", "Respuesta háptica";
    ArpaHapticsSub => "Subtle pulse on hover and press", "Vibración sutil al señalar y pulsar";
    ArpaHapticsHelp => "Emits light tactile pulses on menu controls. In-game haptics stay untouched.", "Emite toques táctiles en los mandos dentro de la interfaz. No afecta a los juegos.";
    ArpaWorkspaceDock => "Workspace dock", "Dock de workspaces";
    ArpaWorkspaceDockSub => "Capsule on the right edge", "Cápsula en el borde derecho";
    ArpaWorkspaceDockHelp => "Point the laser at the screen's right edge to open the PC's workspaces capsule. Pull the trigger to switch.", "Acerca el láser al borde derecho de la pantalla para abrir la cápsula de workspaces del PC. Pulsa el gatillo para cambiar.";
    ArpaWorkspaceDockUnavailable => "Needs a PC on a supported desktop (Hyprland, KDE, COSMIC, Sway, Niri, or X11) with SnailXR 0.23 or newer.", "Necesita un PC con un escritorio compatible (Hyprland, KDE, COSMIC, Sway, Niri o X11) y SnailXR 0.23 o posterior.";
    ArpaWorkspaceDockDwell => "Hover to switch", "Cambiar al apuntar";
    ArpaWorkspaceDockDwellSub => "Rest the laser to switch", "Láser quieto para cambiar";
    ArpaWorkspaceDockDwellHelp => "Switches workspace automatically when you rest the laser over a circle, without pulling the trigger.", "Cambia de escritorio automáticamente al dejar el láser sobre un número, sin pulsar el gatillo.";
    ArpaMotionSub => "Non-vestibular crossfades", "Transiciones sin desplazamiento";
    ArpaMotionHelp => "Replaces sliding and scaling with calm opacity fades.", "Sustituye deslizamientos y zooms por fundidos suaves.";
    ArpaVersionSub => "Installed build", "Versión instalada";
    ArpaVersionHelp => "PC must run a compatible version of SnailXR.", "El PC necesita una versión compatible de SnailXR.";
    ArpaClockHelp => "Choose 12-hour or 24-hour time.", "Cómo se muestra la hora.";
    ArpaPageScale => "Scale", "Escala";
    ArpaPageSleep => "Sleep", "Sueño";
    ArpaZenMode => "Zen mode", "Modo zen";
    ArpaZenSub => "Right stick tap to enter", "Toque al stick derecho para entrar";
    ArpaZenHelp => "Allows entering zen mode with a single right-stick tap. Turn off so games using right-stick click never trigger zen mode.", "Permite entrar al modo zen con un toque al stick derecho. Desactívalo para que los juegos que usan clic del stick derecho no lo activen.";
    ArpaSleepMode => "Sleep mode", "Modo sueño";
    ArpaSleepSub => "Dims smoothly in 1 min", "Se oscurece en un minuto";
    ArpaSleepNow => "Sleep", "Dormir";
    ArpaWakeUp => "Wake up", "Despertar";
    ArpaSleepDimming => "Dimming", "Bajando el brillo";
    ArpaSleepAsleep => "Asleep", "Durmiendo";
    ArpaSleepWaking => "Waking up", "Despertando";
    ArpaSleepHelp => "Dims, then slows the game and rests hand tracking. No controllers? Change the volume and your hands return.", "Baja el brillo, frena el juego y apaga las manos. ¿Sin mandos? Cambia el volumen y tus manos vuelven.";
    ArpaSleepBrightness => "Sleep brightness", "Brillo al dormir";
    ArpaSleepBrightnessSub => "VR, screen and keyboard", "VR, pantalla y teclado";
    ArpaSleepFps => "VR games", "Juegos VR";
    ArpaSleepFpsSub => "FPS limit while asleep", "Límite de FPS al dormir";
    ArpaSleepFpsFree => "free", "libre";
    ArpaSleepFpsHelp => "Lets the PC rest while you sleep. The virtual monitor stays smooth.", "El PC descansa mientras duermes. El monitor virtual no se frena.";
    ArpaSleepScale => "Resolution", "Resolución";
    ArpaSleepScaleSub => "Game resolution while asleep", "Escala del juego al dormir";
    ArpaSleepScaleHelp => "Never exceeds your active scale, which restores on wake.", "Nunca supera tu escala activa y vuelve al despertar.";
    ArpaSleepOldPc => "The SnailXR of this PC is older: only brightness will dim.", "El SnailXR de este PC es más antiguo: solo bajará el brillo.";
    ArpaAlarm => "Alarm", "Alarma";
    ArpaAlarmNone => "No alarm set", "Sin alarmas";
    ArpaAlarmSet => "Set", "Configurar";
    ArpaAlarmChange => "Change", "Cambiar";
    ArpaAlarmHelp => "Rings only when sleep mode is active and the headset is awake.", "Solo suena con el modo sueño activo y el visor encendido.";
    ArpaAlarmIn => "in", "en";
    ArpaAlarms => "Alarms", "Alarmas";
    ArpaAlarmAdd => "Add", "Añadir";
    ArpaAlarmEmpty => "No alarms configured yet.", "Todavía no hay alarmas.";
    ArpaAlarmAtTime => "At a time", "A una hora";
    ArpaAlarmAfter => "After", "Dentro de";
    ArpaAlarmAfterSub => "Starts sleep mode", "Al activar modo sueño";
    ArpaAlarmAfterNote => "Starts counting once sleep mode activates.", "Cuenta desde que se activa el modo sueño.";
    ArpaAlarmHours => "hours", "horas";
    ArpaAlarmMinutes => "minutes", "minutos";
    ArpaAlarmDays => "MTWTFSS", "LMXJVSD";
    ArpaAlarmEveryDay => "Every day", "Todos los días";
    ArpaAlarmWorkdays => "Monday to Friday", "De lunes a viernes";
    ArpaAlarmWeekend => "Weekend", "Fin de semana";
    ArpaAlarmTry => "Preview", "Probar";
    ArpaAlarmStop => "Stop", "Parar";
    ArpaAlarmDelete => "Delete", "Borrar";
    ArpaAlarmDone => "Done", "Listo";
    ArpaAlarmSnooze => "Snooze", "Posponer";
    ArpaAlarmOff => "Turn off", "Apagar";
    ArpaAlarmSnoozeLast => "Cannot be snoozed again.", "Ya no se puede posponer más.";
    ArpaAlarmSnoozeOnce => "Can be snoozed once more.", "Puedes posponerla una vez más.";
    ArpaAlarmSnoozeMore => "Can be snoozed {} more times.", "Puedes posponerla {} veces más.";

    // Reorganized Apple visionOS Settings + Glass Blur options
    ArpaTabConnection => "Connection", "Conexión";
    ArpaTabBody => "Body", "Cuerpo";
    ArpaTabSystem => "System", "Sistema";
    ArpaPageGeneral => "General", "General";
    ArpaPageInterface => "Interface", "Interfaz";
    ArpaPageAdvanced => "Advanced", "Avanzado";
    ArpaGlassBlur => "Glass blur", "Desenfoque de cristal";
    ArpaGlassBlurOff => "Off", "Desactivado";
    ArpaGlassBlurOn => "On", "Activado";
    ArpaGlassBlurHelp => "Real-time GPU backdrop blur behind glass panels, with live GPU frame time.", "Aplica desenfoque en tiempo real detrás de los paneles y muestra su coste en GPU.";
    ArpaGlassBlurSubOff => "No blur · 0.00 ms GPU", "Sin desenfoque · 0.00 ms GPU";
    ArpaGlassBlurSubSolid => "Nothing behind · solid backdrop", "Sin imagen detrás · fondo sólido";
    ArpaGlassBlurSubLive => "Live GPU blur", "Desenfoque en vivo";
    ArpaGlassBlurSubActive => "Blur active · 0.00 ms GPU", "Desenfoque activo · 0.00 ms GPU";
    ArpaPcUnitPlural => "PC", "PCs";
    ArpaSectionPcSub => "PCs, live link, and latency", "PCs, conexión en vivo y latencia";
    ArpaSectionImageSub => "Quality, streaming, and room mix", "Calidad, transmisión y mezcla del entorno";
    ArpaSectionDesktopSub => "Virtual monitor, distance, and curve", "Monitor virtual, distancia y pantalla curva";
    ArpaSectionAudioSub => "Headset volume and microphone", "Volumen en el visor y micrófono";
    ArpaSectionTrackingSub => "Body tracking, proportions, and SlimeVR", "Seguimiento corporal, proporciones y SlimeVR";
    ArpaSectionSettingsSub => "Interface, watch, sleep mode, and system", "Interfaz, reloj, modo sueño y sistema";
    ArpaAudioControlsCaption => "AUDIO CONTROLS", "CONTROLES DE AUDIO";
    ArpaOptionsCaption => "SETTINGS", "OPCIONES";
    ArpaPresetCustomSub => "Custom", "Personalizado";
    WatchMicShort => "Mic", "Micro";
    WatchClipShort => "Clip", "Clip";
    WatchClipsOffShort => "No clips", "Sin clips";
    WatchSavingShort => "Saving...", "Guardando...";
    WatchPausedShort => "Paused", "Pausa";
    WatchNoMusicShort => "No media", "Sin música";
    WatchTelemetry => "Telemetry", "Rendimiento";
    WatchScreenOn => "On", "Activa";
    WatchScreenOff => "Off", "Apagada";
    WatchKeysShown => "Shown", "Visible";
    WatchKeysHidden => "Hidden", "Oculto";
    WatchMicMuted => "Muted", "Silenciado";
    WatchStateActive => "On", "Activo";
    WatchKeysShort => "Keys", "Teclas";
    KeyboardFullLayout => "Full (F1–F12)", "F1–F12";
    KeyboardSpace => "Space", "Espacio";
    NotificationFallbackTitle => "Notification", "Notificación";
    GamesJustNow => "Just now", "Ahora mismo";
    GamesAgo => "{} ago", "Hace {}";
    GamesDay => "day", "día";
    GamesDays => "days", "días";
    GamesClosesIn => "Closes in", "Se cierra en";
    GamesOpening => "Opening…", "Abriendo…";
    GamesNotInVr => "did not enter VR", "no entró en VR";
    GamesNotOpened => "did not open", "no se abrió";
    GamesCheckSteam => "Check Steam on the PC", "Mira Steam en el PC";
    GamesOtherOpen => "Another VR game is open", "Hay otro juego VR abierto";
    GamesNotInstalled => "It is no longer installed", "Ya no está instalado";
    GamesRetry => "Try again", "Reintentar";
    GamesOnPc => "VR games on", "Juegos VR en";
    ArpaGames => "Games on connect", "Juegos al conectar";
    ArpaGamesSub => "Panel with your last 3", "Panel con los 3 últimos";
    ArpaGamesHelp => "Offers your last VR games for 20 seconds when you connect. They are always in Connection, PCs.", "Ofrece tus últimos juegos VR durante 20 segundos al conectarte. Siempre están en Conexión, PCs.";
    NoMediaPlayingSub => "Play media on your PC", "Abre música en tu PC";
    PerfRender => "Render", "Render";
    PerfEncode => "Encode", "Codif.";
    PerfWifi => "Wi-Fi", "Wi-Fi";
    PerfDecode => "Decode", "Decod.";
    PerfBudget => "Budget", "Límite";
    PerfDropped => "Dropped", "Perdidos";
    PerfPin => "Pin", "Fijar";
    PerfPinned => "Pinned", "Fijo";
    PerfBattery => "Battery", "Batería";
    PerfCharging => "charging", "cargando";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts::{Fonts, Weight};

    #[test]
    fn every_text_is_present_and_trimmed() {
        for id in TextId::ALL {
            for language in Language::ALL {
                let text = id.text(language);
                assert!(!text.is_empty(), "{id:?} {language:?}");
                assert_eq!(text, text.trim(), "{id:?} {language:?}");
            }
        }
    }

    #[test]
    fn every_character_exists_in_both_fonts() {
        let fonts = Fonts::embedded().unwrap();
        for weight in [Weight::Medium, Weight::Bold] {
            for id in TextId::ALL {
                for language in Language::ALL {
                    let text = id.text(language);
                    assert!(fonts.covers(weight, text), "{id:?} {language:?}: {text}");
                }
            }
            for language in Language::ALL {
                assert!(fonts.covers(weight, language.native_name()));
            }
        }
    }

    #[test]
    fn spanish_is_actually_translated() {
        let identical = TextId::ALL
            .iter()
            .filter(|id| id.text(Language::English) == id.text(Language::Spanish))
            .count();
        // Brand names, codecs and loanwords ("Stream", "Bitrate"…) may match.
        assert!(identical * 5 < TextId::ALL.len(), "{identical} identical");
    }

    #[test]
    fn language_codes_round_trip() {
        for language in Language::ALL {
            assert_eq!(Language::from_code(language.code()), Some(language));
        }
        assert_eq!(Language::from_code("ar"), None);
        assert_eq!(Language::from_code(""), None);
        assert_eq!(Language::default(), Language::English);
        assert!(Language::ALL.len() >= 30);
    }

    #[test]
    fn locales_of_the_headset_and_of_the_desktop_are_understood() {
        use Language as L;
        for (locale, language) in [
            ("es-419", Some(L::Spanish)),
            ("es_MX.UTF-8", Some(L::Spanish)),
            ("en-GB", Some(L::English)),
            ("de_DE@euro", Some(L::German)),
            ("pt-BR", Some(L::PortugueseBrazil)),
            ("pt_PT.UTF-8", Some(L::PortuguesePortugal)),
            ("no", Some(L::Norwegian)),
            ("nb-NO", Some(L::Norwegian)),
            ("nn_NO", Some(L::Norwegian)),
            ("tl-PH", Some(L::Filipino)),
            ("in-ID", Some(L::Indonesian)),
            ("zh-CN", Some(L::ChineseSimplified)),
            ("zh-Hans-SG", Some(L::ChineseSimplified)),
            ("zh_TW.UTF-8", Some(L::ChineseTraditional)),
            ("zh-Hant-HK", Some(L::ChineseTraditional)),
            ("zh-HK", Some(L::ChineseTraditional)),
            ("ar-EG", None),
            ("C.UTF-8", None),
            ("POSIX", None),
            ("", None),
        ] {
            assert_eq!(L::from_locale(locale), language, "{locale}");
        }
    }

    #[test]
    fn every_language_is_translated_whole_and_keeps_the_gaps() {
        // Names, the same in every language.
        const SAME: [TextId; 10] = [
            TextId::PresetUltra,
            TextId::AutoDrs,
            TextId::TrackingSlimeVr,
            TextId::TrackingStandable,
            TextId::TrackingMeta,
            TextId::TrackingPico,
            TextId::ClipFolder,
            TextId::VramLabel,
            TextId::ArpaPageObs,
            TextId::PerfWifi,
        ];
        // Texts of the previous menu («Rocío») that «Arpa» does not have, and of screens that no
        // longer exist: they stay in English.
        const OLD: [TextId; 75] = [
            TextId::AppTitle,
            TextId::HoldStickToOpen,
            TextId::HoldStickToToggle,
            TextId::PairNeededOpenMenu,
            TextId::DropPc,
            TextId::DropSettings,
            TextId::PcsOnNetwork,
            TextId::LastServer,
            TextId::StateSyncingClock,
            TextId::StateWaitingForStream,
            TextId::StateWaitingShort,
            TextId::StateStreaming,
            TextId::StateCannotConnect,
            TextId::StateRetrying,
            TextId::StateStopped,
            TextId::NoServerConfigured,
            TextId::Attempt,
            TextId::PcAvailable,
            TextId::ServerBusyShort,
            TextId::PickAPc,
            TextId::PresetCustom,
            TextId::DynamicResolution,
            TextId::AutoDrsMayLowerQuality,
            TextId::AudioVolume,
            TextId::AudioUnavailable,
            TextId::ErrorCorrection,
            TextId::AppliesNextAppStart,
            TextId::StatsOverlay,
            TextId::StatsCompact,
            TextId::StatsFull,
            TextId::DesktopVideo,
            TextId::BodyTrackers,
            TextId::BodyUnavailable,
            TextId::BodyOffHint,
            TextId::TrackingResetting,
            TextId::WindowMustBeVisible,
            TextId::Curvature,
            TextId::CaptureRate,
            TextId::ScrollSpeed,
            TextId::DominantHand,
            TextId::FrameRate,
            TextId::PacketLoss,
            TextId::NoVideoYet,
            TextId::MsOfLatency,
            TextId::FramesPerSecondShort,
            TextId::RoundTripShort,
            TextId::LateShort,
            TextId::LastFortyFiveSeconds,
            TextId::VideoSize,
            TextId::DesktopUnavailableHint,
            TextId::DesktopVrRunning,
            TextId::ToggleVirtualKeyboard,
            TextId::MenuHoldTime,
            TextId::WatchHandAndFormat,
            TextId::ReduceMotionHelp,
            TextId::ControllerSafeguardsHelp,
            TextId::ClipsHint,
            TextId::ClipShort,
            TextId::ToolbarLocked,
            TextId::ToolbarUnlocked,
            TextId::ToolbarCurved,
            TextId::ToolbarFlat,
            TextId::DesktopLoading,
            TextId::ArpaPageStream,
            TextId::ArpaPageCompositor,
            TextId::ArpaPageQuality,
            TextId::ArpaWorking,
            TextId::ArpaColorSub,
            TextId::ArpaColorHelp,
            TextId::ArpaColorNacre,
            TextId::ArpaColorDew,
            TextId::ArpaColorBlue,
            TextId::ArpaColorRed,
            TextId::ArpaColorSilver,
            TextId::PerfBudget,
        ];
        for language in Language::ALL {
            if matches!(language, Language::English | Language::Spanish) {
                continue;
            }
            for id in TextId::ALL {
                let expected = !SAME.contains(id) && !OLD.contains(id);
                assert_eq!(
                    id.translated(language).is_some(),
                    expected,
                    "{id:?} {language:?}"
                );
            }
            for id in TextId::ALL {
                let gaps = id.text(language).matches("{}").count();
                assert!(gaps <= 1, "{id:?} {language:?}");
                if id.text(Language::English).contains("{}") {
                    assert_eq!(gaps, 1, "{id:?} {language:?}");
                }
            }
        }
    }
}
