//! Menu strings in English (default, D7) and Spanish.
//!
//! Every [`TextId`] is declared once with both translations, so a missing
//! translation does not compile; tests check that no string is empty and that
//! the embedded fonts have every character.

/// Menu language.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Language {
    #[default]
    English,
    Spanish,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::Spanish];

    /// ISO 639-1 code used in `snailxr_settings.conf` (`language=`).
    pub const fn code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Spanish => "es",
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
            Self::English => "English",
            Self::Spanish => "Español",
        }
    }
}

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

            /// Text in `language`.
            pub const fn text(self, language: Language) -> &'static str {
                match language {
                    Language::English => match self { $(Self::$id => $en,)* },
                    Language::Spanish => match self { $(Self::$id => $es,)* },
                }
            }
        }
    };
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
    OtherPcs => "Other PCs", "Otros PC";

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
    DropPulse => "Pulse", "Pulso";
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
    PulseWaitsForVideo => "Pulse starts with the first picture from the PC.", "El pulso empieza con la primera imagen del PC.";
    EnterIp => "Type the PC's IP address", "Escribe la IP del PC";
    InvalidIp => "That is not a valid IPv4 address.", "No es una dirección IPv4 válida.";
    SettingsUnreadable => "snailxr_settings.conf could not be read, so defaults are in use and changes here are not saved.", "No se pudo leer snailxr_settings.conf: se usan los valores por defecto y los cambios de aquí no se guardan.";
    Protocol => "Protocol", "Protocolo";
    StateCompatibilityMode => "Compatibility mode: update SnailXR on the PC for all features", "Modo compatibilidad: actualiza SnailXR en el PC para tener todas las funciones";

    // Connection issues
    IssueServerNotRunning => "The PC refused the connection. Is snail-server running?", "El PC rechazó la conexión. ¿Está corriendo snail-server?";
    IssueServerUnreachable => "The PC does not answer. Check its IP and that both devices are on the same network.", "El PC no responde. Revisa su IP y que ambos estén en la misma red.";
    IssueServerNotResponding => "The PC accepted the connection but did not finish the handshake.", "El PC aceptó la conexión pero no completó el saludo.";
    IssueProtocolUnsupported => "This PC uses an incompatible SnailXR version. Update the PC or the headset app.", "Este PC usa una versión de SnailXR incompatible. Actualiza el PC o la app del visor.";
    IssueConnectionLost => "Lost the connection to the PC.", "Se perdió la conexión con el PC.";
    IssueServerClosedSession => "The PC closed the session.", "El PC cerró la sesión.";

    // Stream
    QualityPreset => "Quality preset", "Calidad";
    PresetLow => "Low", "Baja";
    PresetMedium => "Medium", "Media";
    PresetHigh => "High", "Alta";
    PresetUltra => "Ultra", "Ultra";
    PresetCustom => "Custom", "Personalizada";
    ResolutionPerEye => "Resolution per eye", "Resolución por ojo";
    PerEye => "per eye", "por ojo";
    OfTheArea => "area", "del área";
    OnServerRestart => "On server restart", "Al reiniciar el servidor";
    OnReopen => "On reopen", "Al reabrir";
    WhatYouHear => "What you hear", "Lo que oyes";
    WhatYouSay => "What you say", "Lo que dices";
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
    SgsrFixedSharpnessNote => "SGSR uses fixed sharpness on upscale", "SGSR usa nitidez fija al reescalar";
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
    BodyFloorFailed => "Rest a controller on the floor, then set the floor.", "Apoya un mando en el suelo y luego fija el suelo.";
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
    TrackingPause => "Pause tracking", "Pausar tracking";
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
    FrameRate => "Frame rate", "Imágenes por segundo";
    PacketLoss => "Packet loss", "Pérdida de paquetes";
    LateFrames => "Late frames", "Frames tardíos";
    RoundTrip => "Network round trip", "Ida y vuelta de red";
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
    ClipCodec => "Codec", "Codec";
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
    WatchLayoutPerformance => "Performance", "Rendimiento";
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
    WatchHeadset => "Headset", "Visor";
    WatchCharging => "Charging", "Cargando";
    WatchMonitor => "Monitor", "Monitor";
    WatchMute => "MUTE", "MUTE";

    // «Arpa» menu (plan `ARPA_MENU_PLAN.md`). `…Sub` goes under the name of a
    // row (about 34 characters) and `…Help` at the foot of the menu (two
    // lines of about 60).
    ArpaPagePcs => "PCs", "PCs";
    ArpaPageLink => "Connection", "Conexión";
    ArpaPageStream => "Stream", "Stream";
    ArpaPageHeadset => "Headset", "Visor";
    ArpaPageCompositor => "Clarity", "Nitidez";
    ArpaPagePassthrough => "Room", "Cuarto";
    ArpaRoomMix => "Room mix", "Mezcla del cuarto";
    ArpaRoomMixSub => "Room over the game", "El cuarto sobre el juego";
    ArpaRoomMixHelp => "Switched on from the watch.", "Se activa desde el reloj.";
    ArpaRoomMode => "Mode", "Modo";
    ArpaRoomModeSub => "How the room appears", "Cómo se ve el cuarto";
    ArpaRoomModeMix => "Mix", "Mezcla";
    ArpaRoomWindow => "Window", "Ventana";
    ArpaWindowWidth => "Width", "Ancho";
    ArpaWindowDistance => "Distance", "Distancia";
    ArpaWindowHeight => "Height", "Altura";
    ArpaWindowSub => "Of the room window", "De la ventana del cuarto";
    ArpaWindowHelp => "It stays where you look as the watch closes.", "Se queda donde miras al cerrar el reloj.";
    ArpaStreamSized => "Size 1:1", "Tamaño 1:1";
    ArpaStreamSizedSub => "Scales the picture once", "Escala la imagen una vez";
    ArpaStreamSizedHelp => "Draws at the size the PC sends, instead of the one the headset recommends. Text may look sharper.", "Dibuja al tamaño que envía el PC, no al que recomienda el visor. El texto puede verse más nítido.";
    ArpaFilter => "Headset filter", "Filtro del visor";
    ArpaFilterSub => "Smooths or sharpens edges", "Suaviza o afila los bordes";
    ArpaFilterHelp => "«Supersample» smooths. «Sharpen» also sharpens: it adds to the sharpness of the PC.", "«Supermuestreo» suaviza. «Afilar» además afila: se suma a la nitidez del PC.";
    ArpaFilterDouble => "Sharpens twice: lower the PC's", "Afila dos veces: baja la del PC";
    ArpaFilterOff => "Off", "No";
    ArpaFilterSuper => "Supersample", "Supermuestreo";
    ArpaFilterSharp => "Sharpen", "Afilar";
    ArpaDither => "Smooth gradients", "Degradados suaves";
    ArpaDitherSub => "Fine grain, no banding", "Grano fino, sin bandas";
    ArpaDitherHelp => "Adds a very fine grain to the PC's picture so dark gradients do not show steps.", "Añade un grano muy fino a la imagen del PC para que los degradados oscuros no hagan escalones.";
    ArpaColorSpace => "Panel colors", "Color del panel";
    ArpaColorSpaceSub => "How colors are read", "Cómo se leen los colores";
    ArpaColorSpaceHelp => "«Rec.709» is what the PC encodes. Going back to «Auto» applies when SnailXR reopens.", "«Rec.709» es lo que codifica el PC. Volver a «Auto» se aplica al reabrir SnailXR.";
    ArpaColorSpaceAuto => "Auto", "Auto";
    ArpaColorSpaceRaw => "Raw", "Sin tocar";
    ArpaPageScreen => "Screen", "Pantalla";
    ArpaPageVideo => "Video", "Vídeo";
    ArpaPageSource => "Source", "Fuente";
    ArpaPageCalibrate => "Set up", "Ajustar";
    ArpaPageResets => "Resets", "Resets";
    ArpaPageOffsets => "Offsets", "Offsets";
    ArpaPageHands => "Hands", "Manos";
    ArpaPageClips => "Clips", "Clips";
    ArpaPageObs => "OBS", "OBS";
    ArpaPageQuality => "Quality", "Calidad";
    ArpaPageWatch => "Watch", "Reloj";
    ArpaPageMenu => "Menu", "Menú";
    ArpaKeyTrigger => "Trigger", "Gatillo";
    ArpaKeyStick => "Press left stick", "Pulsar stick izq.";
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
    ArpaOpenPad => "Type it", "Escribirla";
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
    ArpaCustom => "Own", "Propia";
    ArpaQualityHelp => "Changes the resolution and the bitrate at once.", "Cambia a la vez la resolución y el bitrate.";
    ArpaBitrateSub => "More is cleaner", "Más es más limpio";
    ArpaBitrateHelp => "Raise it if you see smudges when you turn your head. Lower it if it stutters.", "Súbelo si ves manchas al girar la cabeza. Bájalo si hay tirones.";
    ArpaScaleSub => "Size the game is drawn at", "Tamaño al que dibuja el juego";
    ArpaScaleHelp => "It is what weighs the most on the graphics card.", "Es lo que más pesa en la tarjeta gráfica.";
    ArpaScaleAutoHelp => "Auto-DRS chooses it. Turn it off in the row below to set it.", "La elige Auto-DRS. Para cambiarla, apágalo en la fila de abajo.";
    ArpaSharpnessSub => "You notice it on text", "Se nota en los textos";
    ArpaSharpnessHelp => "Goes over the edges. Too much of it leaves halos.", "Repasa los bordes. Muy alta, deja halos.";
    ArpaAdaptiveSub => "Drops only if the network fails", "Baja solo si la red falla";
    ArpaAdaptiveHelp => "Avoids cuts, even if the picture loses detail for a moment.", "Evita los cortes, aunque la imagen pierda detalle un momento.";
    ArpaRefreshSub => "Pictures per second", "Imágenes por segundo";
    ArpaRefreshHelp => "Higher looks smoother, but the PC has less time for each picture.", "Más alta se ve más fluida, pero el PC tiene menos tiempo para cada imagen.";
    ArpaOpticsHelp => "«Headset» uses the real measures of your lenses. It applies the next time you open SnailXR.", "«Visor» usa las medidas reales de tus lentes. Se aplica la próxima vez que abras SnailXR.";
    Foveation => "Foveated video", "Vídeo foveado";
    ArpaFoveationSub => "More detail in the centre", "Más detalle en el centro";
    ArpaFoveationHelp => "The edges travel smaller. Not used on the PC desktop.", "Los bordes viajan más pequeños. No se usa en el escritorio del PC.";
    FoveationOff => "Off", "No";
    FoveationSubtle => "Subtle", "Suave";
    FoveationBalanced => "Balanced", "Media";
    FoveationStrong => "Strong", "Fuerte";
    ArpaResampleSub => "How the picture is enlarged", "Cómo se amplía la imagen";
    ArpaResampleHelp => "You only notice it when the render scale is not 100 %.", "Solo se nota cuando la escala de render no es 100 %.";
    ArpaCodecHelp => "«Auto» picks the best one your graphics card and the headset understand.", "«Auto» elige el mejor que entienden tu tarjeta gráfica y el visor.";
    ArpaDrsSub => "It may lower the quality", "Puede bajar la calidad";
    ArpaDrsHelp => "Lowers the resolution when the graphics card cannot keep up.", "Reduce la resolución cuando la tarjeta gráfica no llega.";
    ArpaInVr => "Screen in VR", "Pantalla en VR";
    ArpaInVrSub => "Your monitor, inside the game", "Tu monitor, dentro del juego";
    ArpaInVrHelp => "Closes this menu and shows or hides the screen. A tap on Menu does it too.", "Cierra este menú y saca o guarda la pantalla. También con un toque a Menú.";
    ArpaSizeSub => "Width of the screen", "Ancho de la pantalla";
    ArpaDesktopShapeHelp => "For the screen you see when no VR game is open.", "Para la pantalla que ves cuando no hay un juego de VR abierto.";
    ArpaDistanceSub => "From you to the screen", "De ti a la pantalla";
    ArpaDistanceHelp => "If the text tires your eyes, bring it closer before making it bigger.", "Si el texto te cansa la vista, acércala antes que agrandarla.";
    ArpaCurvedSub => "The sides look at you", "Los lados miran hacia ti";
    ArpaCurvedHelp => "The edges read as well as the middle.", "Los bordes se leen igual que el centro.";
    ArpaRecenter => "Recenter", "Recentrar";
    ArpaRecenterSub => "Brings it to where you look", "La trae adonde miras";
    ArpaRecenterHelp => "It also works lying down.", "Sirve también tumbado.";
    ArpaMonitorSub => "The one you see here", "El que ves aquí";
    ArpaMonitorHelp => "Chooses which monitor of the PC is sent.", "Elige qué monitor del PC se envía.";
    ArpaDeskResolutionSub => "Of the desktop video", "Del vídeo del escritorio";
    ArpaDeskBitrateSub => "Apart from the game", "Aparte del juego";
    ArpaDeskBitrateHelp => "Text needs little. Raise it to watch videos.", "Para leer basta con poco. Súbelo para ver vídeos.";
    ArpaKeyboardSub => "Under the PC's screen", "Bajo la pantalla del PC";
    ArpaKeyboardHelp => "Closes this menu so you can see it.", "Cierra este menú para que puedas verlo.";
    ArpaAudioSub => "The PC's sound", "El sonido del PC";
    ArpaAudioHelp => "Brings the sound of the game and the desktop to the headset.", "Trae el sonido del juego y del escritorio al visor.";
    ArpaVolumeSub => "The PC's volume", "Volumen del PC";
    ArpaVolumeHelp => "It adds to the headset's own volume.", "Se suma al volumen del propio visor.";
    ArpaMicSub => "The headset's", "El del visor";
    ArpaMicHelp => "Takes your voice to the PC like any other microphone.", "Lleva tu voz al PC como un micrófono normal.";
    ArpaGainSub => "Gain of your voice", "Ganancia de tu voz";
    ArpaGainHelp => "Raise it if they hear you low. Too high may distort.", "Súbela si te oyen bajo. Muy alta puede saturar.";
    ArpaLatencySub => "Good under 60", "Bien por debajo de 60";
    ArpaLatencyHelp => "How long one of your movements takes to be seen.", "Lo que tarda un movimiento tuyo en verse.";
    ArpaFrames => "Pictures", "Imágenes";
    ArpaFramesSub => "Good near your refresh rate", "Bien cerca de tu frecuencia";
    ArpaFramesHelp => "If they drop, the PC cannot keep up or the network loses pictures.", "Si bajan, el PC no llega o la red pierde imágenes.";
    ArpaRoundTrip => "Round trip", "Ida y vuelta";
    ArpaRoundTripSub => "Good under 12", "Bien por debajo de 12";
    ArpaRoundTripHelp => "The network between the headset and the PC. If it rises, move closer to the router.", "La red entre el visor y el PC. Si sube, acércate al router.";
    ArpaLate => "Late", "Tardías";
    ArpaLateSub => "In the last 45 s", "En los últimos 45 s";
    ArpaLateHelp => "Pictures that arrived late and you did not see.", "Imágenes que llegaron tarde y no viste.";
    ArpaReceived => "What arrives", "Lo que llega";
    ArpaReceivedSub => "Both eyes", "Los dos ojos";
    ArpaReceivedHelp => "Size and codec of the video your headset receives.", "Tamaño y códec del vídeo que recibe tu visor.";
    ArpaSourceSub => "Trackers for the game", "Trackers para el juego";
    ArpaSourceHelp => "«Estimated» works out legs and hips without physical trackers.", "«Estimado» calcula piernas y cadera sin trackers físicos.";
    ArpaAutoReal => "Move to SlimeVR", "Pasar a SlimeVR";
    ArpaAutoRealSub => "When trackers appear", "Al detectar trackers";
    ArpaAutoRealHelp => "Changes the source as soon as you turn your physical trackers on.", "Cambia de fuente en cuanto enciendes los trackers físicos.";
    ArpaSetSub => "How many the game sees", "Cuántos ve el juego";
    ArpaSetHelp => "Three: hip and feet. Six adds the knees and the chest. Eight, the elbows.", "Tres: cadera y pies. Seis añade rodillas y pecho. Ocho, los codos.";
    ArpaSitSub => "If you play on a chair", "Si juegas en una silla";
    ArpaSitHelp => "«Auto» notices it from the height of your head.", "«Auto» lo nota por la altura de tu cabeza.";
    ArpaPostureSub => "What SnailXR understands", "Lo que entiende SnailXR";
    ArpaPostureHelp => "If it does not match how you are, calibrate on the next page.", "Si no coincide con cómo estás, calibra en la página siguiente.";
    ArpaTrackersSub => "The ones SlimeVR sees", "Los que ve SlimeVR";
    ArpaTrackersDriver => "Resets need SlimeVR's window", "Los resets piden abrir SlimeVR";
    ArpaPauseSub => "The body stays still", "El cuerpo se queda quieto";
    ArpaPauseHelp => "Useful to move or put on the trackers.", "Útil para mover o ponerte los trackers.";
    ArpaCalibrateName => "Calibrate the body", "Calibrar el cuerpo";
    ArpaCalibrateSub => "It takes 3 seconds", "Tarda 3 segundos";
    ArpaStill => "Stay still", "Quieto";
    ArpaFloorSub => "With a controller on the floor", "Con un mando en el suelo";
    ArpaFeetSub => "If they were left behind", "Si se han quedado atrás";
    ArpaFeetHelp => "Puts the feet under you again.", "Vuelve a poner los pies debajo de ti.";
    ArpaFeetLabel => "Reset", "Recolocar";
    ArpaFloorLabel => "Set", "Fijar";
    ArpaSmoothingSub => "Less shaking, a little slower", "Menos temblor, algo más lento";
    ArpaSmoothingHelp => "Raise it if the legs tremble. Lower it if they follow you late.", "Súbelo si las piernas tiemblan. Bájalo si te siguen tarde.";
    ArpaStepSub => "When you walk", "Al caminar";
    ArpaStepHelp => "Raise it if the feet fall short when you walk.", "Súbela si los pies se quedan cortos al caminar.";
    ArpaYaw => "Yaw reset", "Reset de yaw";
    ArpaYawSub => "If the body is turned", "Si el cuerpo está girado";
    ArpaYawHelp => "Look ahead and stay still until it ends.", "Mira al frente y quédate quieto hasta que termine.";
    ArpaFull => "Full reset", "Reset completo";
    ArpaFullSub => "When you put the trackers on", "Al ponerte los trackers";
    ArpaFullHelp => "Stand straight, look ahead and let your arms hang.", "Ponte recto, mira al frente y deja caer los brazos.";
    ArpaMounting => "Mounting", "Montaje";
    ArpaMountingSub => "If the legs bend the wrong way", "Si las piernas doblan al revés";
    ArpaMountingHelp => "After a full reset: bend your knees like a skier and stay still.", "Después de un reset completo: flexiona las rodillas como un esquiador y quédate quieto.";
    ArpaResetLabel => "Start", "Empezar";
    ArpaDelaySub => "Before each reset", "Antes de cada reset";
    ArpaDelayHelp => "Time to get into position after pressing.", "Tiempo para colocarte después de pulsar.";
    ArpaHeightSub => "«Auto» measures it when calibrating", "«Auto» la mide al calibrar";
    ArpaHeightHelp => "Your height without shoes. The rest of the measures come from it.", "Tu altura sin zapatos. De ella salen las demás medidas.";
    ArpaFromHeight => "Worked out from your height", "Sale de tu altura";
    ArpaByHand => "Set by you", "Puesta por ti";
    ArpaPartHelp => "Change it only if the body does not fit you.", "Cámbiala solo si el cuerpo no te encaja.";
    ArpaPartReadHelp => "It fills what is left between the other measures.", "Rellena lo que queda entre las demás medidas.";
    ArpaResetMeasures => "All the measures", "Todas las medidas";
    ArpaResetMeasuresSub => "As they were at first", "Como al principio";
    ArpaResetMeasuresHelp => "Forgets the measures you set by hand.", "Olvida las medidas que has puesto a mano.";
    ArpaClipsSub => "In the PC's memory", "En la memoria del PC";
    ArpaClipsHelp => "Remembers the last moments of play so you can save them.", "Recuerda los últimos momentos de juego para que puedas guardarlos.";
    ArpaLengthSub => "What each clip covers", "Lo que abarca cada clip";
    ArpaLengthHelp => "The longer, the more memory it uses on the PC.", "Cuanto más largo, más memoria usa en el PC.";
    ArpaSaveName => "Save now", "Guardar ahora";
    ArpaSaveHelp => "Saves what has just happened.", "Guarda lo que acaba de pasar.";
    ArpaVoiceSub => "In the clips", "En los clips";
    ArpaVoiceHelp => "Adds your microphone to the clip's sound.", "Añade tu micrófono al sonido del clip.";
    ArpaBuffer => "Recorded", "Grabado";
    ArpaBufferHelp => "What a clip would keep if you saved it now.", "Lo que guardaría un clip si lo guardaras ahora.";
    ArpaClipQualitySub => "Of the saved clips", "De los clips guardados";
    ArpaClipQualityHelp => "It does not change what you see in the headset.", "No cambia lo que ves en el visor.";
    ArpaClipCodecHelp => "H.264 opens everywhere. HEVC and AV1 take less space.", "H.264 se abre en todas partes. HEVC y AV1 ocupan menos.";
    ArpaMirrorSub => "Only OBS can see it", "Solo OBS lo ve";
    ArpaMirrorHelp => "Sends the view of the game to OBS on this PC.", "Envía la vista del juego a OBS en este PC.";
    ArpaMirrorSizeSub => "Height of the picture", "Alto de la imagen";
    ArpaMirrorSizeHelp => "Of what OBS receives. The headset stays the same.", "De lo que recibe OBS. El visor sigue igual.";
    ArpaMirrorViewSub => "What is seen in OBS", "Lo que se ve en OBS";
    ArpaMirrorViewHelp => "16:9 fills a normal video. «Eye» is the whole picture of one eye.", "16:9 llena un vídeo normal. «Ojo» es la imagen entera de un ojo.";
    ArpaObsHelp => "On the PC: run tools/install_obs_plugin.sh and add the source SnailXR (VR view) in OBS.", "En el PC: ejecuta tools/install_obs_plugin.sh y añade en OBS la fuente SnailXR (vista VR).";
    ArpaHoldName => "Hold the right stick", "Mantener el joystick derecho";
    ArpaHoldSub => "To open this menu", "Para abrir este menú";
    ArpaHoldHelp => "Shorter is handier. Longer avoids opening it by mistake.", "Más corto es más cómodo. Más largo evita abrirlo sin querer.";
    ArpaLanguageSub => "Of the menu and the watch", "Del menú y del reloj";
    ArpaLanguageHelp => "It changes at once.", "Cambia al momento.";
    ArpaSafeguards => "Protect controllers", "Proteger mandos";
    ArpaSafeguardsSub => "When out of view", "Al perderlos de vista";
    ArpaSafeguardsHelp => "The hand stays put instead of flying off.", "La mano se queda quieta en vez de salir volando.";
    ArpaSpaceSub => "Hold Menu and move your hand", "Mantén Menú y mueve la mano";
    ArpaSpaceHelp => "Moves the game's world with you. A double tap puts it back.", "Mueve el mundo del juego contigo. Un doble toque lo devuelve a su sitio.";
    ArpaWatchSub => "Time, battery and notices", "Hora, batería y avisos";
    ArpaWatchHelp => "With «When I look» it appears when you turn your wrist.", "Con «Al mirarlo» aparece cuando giras la muñeca.";
    ArpaWatchHandSub => "Where you wear it", "Dónde lo llevas";
    ArpaWatchHandHelp => "The laser for it comes from the other hand.", "El láser para usarlo sale de la otra mano.";
    ArpaClockSub => "Of the watch", "Del reloj";
    ArpaWatchLayoutSub => "What it shows first", "Lo que enseña primero";
    ArpaWatchLayoutHelp => "«Music» and «Performance» open on that. «Compact» has no Monitor button.", "«Música» y «Rendimiento» se abren por ahí. «Compacto» no tiene el botón Monitor.";
    ArpaColorSub => "Of the whole menu", "De todo el menú";
    ArpaColorHelp => "Pressing the left stick goes to the next one.", "Pulsar el stick izquierdo pasa al siguiente.";
    ArpaColorNacre => "Nacre", "Nácar";
    ArpaColorDew => "Dew", "Rocío";
    ArpaColorBlue => "Blue", "Azul";
    ArpaColorRed => "Red", "Rojo";
    ArpaColorSilver => "Silver", "Plata";
    ArpaHaptics => "Vibration", "Vibración";
    ArpaHapticsSub => "On pointing and pressing", "Al apuntar y al pulsar";
    ArpaHapticsHelp => "A short tap of the controller in this menu. Games keep theirs.", "Un toque corto del mando en este menú. Los juegos conservan la suya.";
    ArpaMotionSub => "Without bounces", "Sin rebotes";
    ArpaMotionHelp => "Everything answers the same, but without moving on the way.", "Todo responde igual, pero sin moverse por el camino.";
    ArpaVersionSub => "Of this app", "De esta app";
    ArpaVersionHelp => "The PC needs a compatible version of SnailXR.", "El PC necesita una versión compatible de SnailXR.";
    ArpaClockHelp => "How the time is written.", "Cómo se escribe la hora.";
    ArpaPageScale => "Scale", "Escala";
    ArpaPageSleep => "Sleep", "Sueño";
    ArpaSleepMode => "Sleep mode", "Modo sueño";
    ArpaSleepSub => "Dims in a minute", "Se oscurece en un minuto";
    ArpaSleepNow => "Sleep", "Dormir";
    ArpaWakeUp => "Wake up", "Despertar";
    ArpaSleepDimming => "Dimming", "Bajando el brillo";
    ArpaSleepAsleep => "Asleep", "Durmiendo";
    ArpaSleepWaking => "Waking up", "Despertando";
    ArpaSleepHelp => "First the brightness goes down, then the game slows down. Wake up here or with the alarm.", "Primero baja el brillo y luego se frena el juego. Se despierta aquí o con la alarma.";
    ArpaSleepBrightness => "Brightness", "Brillo al dormir";
    ArpaSleepBrightnessSub => "VR, screen and keyboard", "VR, pantalla y teclado";
    ArpaSleepFps => "VR games", "Juegos VR";
    ArpaSleepFpsSub => "Frames per second", "Imágenes por segundo";
    ArpaSleepFpsFree => "free", "libre";
    ArpaSleepFpsHelp => "Gives the PC a rest while you sleep. The monitor is never slowed down.", "El PC descansa mientras duermes. El monitor nunca se frena.";
    ArpaSleepScale => "Resolution", "Resolución";
    ArpaSleepScaleSub => "Of the game, asleep", "Del juego, al dormir";
    ArpaSleepScaleHelp => "Never above your own scale, which comes back when you wake up.", "Nunca más que tu escala, que vuelve al despertar.";
    ArpaSleepOldPc => "The SnailXR of this PC is older: only the brightness will go down.", "El SnailXR de este PC es más antiguo: solo bajará el brillo.";
    ArpaAlarm => "Alarm", "Alarma";
    ArpaAlarmNone => "None set", "Ninguna puesta";
    ArpaAlarmSet => "Set", "Poner";
    ArpaAlarmChange => "Change", "Cambiar";
    ArpaAlarmHelp => "It only rings with sleep mode on and the headset turned on.", "Solo suena con el modo sueño puesto y el visor encendido.";
    ArpaAlarmIn => "in", "en";
    ArpaAlarms => "Alarms", "Alarmas";
    ArpaAlarmAdd => "Add", "Añadir";
    ArpaAlarmEmpty => "There are no alarms yet.", "Todavía no hay alarmas.";
    ArpaAlarmAtTime => "At a time", "A una hora";
    ArpaAlarmAfter => "After", "Dentro de";
    ArpaAlarmAfterSub => "From falling asleep", "Desde que te duermes";
    ArpaAlarmAfterNote => "It counts from the moment sleep mode starts.", "Cuenta desde que se pone el modo sueño.";
    ArpaAlarmHours => "hours", "horas";
    ArpaAlarmMinutes => "minutes", "minutos";
    ArpaAlarmDays => "MTWTFSS", "LMXJVSD";
    ArpaAlarmEveryDay => "Every day", "Todos los días";
    ArpaAlarmWorkdays => "Monday to Friday", "De lunes a viernes";
    ArpaAlarmWeekend => "Weekend", "Fin de semana";
    ArpaAlarmTry => "Listen to it", "Oírla";
    ArpaAlarmStop => "Stop", "Parar";
    ArpaAlarmDelete => "Delete", "Borrar";
    ArpaAlarmDone => "Done", "Listo";
    ArpaAlarmSnooze => "Snooze", "Posponer";
    ArpaAlarmOff => "Turn off", "Apagar";
    ArpaAlarmSnoozeLast => "It cannot be snoozed again.", "Ya no se puede posponer más.";
    ArpaAlarmSnoozeOnce => "You can snooze it once more.", "Puedes posponerla una vez más.";
    ArpaAlarmSnoozeMore => "You can snooze it {} more times.", "Puedes posponerla {} veces más.";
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
        assert_eq!(Language::from_code("fr"), None);
        assert_eq!(Language::default(), Language::English);
    }
}
