//! Words of the controller guide. They name what a control does and nothing
//! else; the prototype approved on 2026-12-31 has the same ones.

use snail_ui::Language;

use super::Lesson;

/// What the card says during a lesson.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LessonText {
    pub title: &'static str,
    pub line: &'static str,
    /// Second half: its title when it changes, and its line.
    pub then: Option<(Option<&'static str>, &'static str)>,
    /// Left behind when it is done.
    pub note: Option<&'static str>,
    /// Shown for a moment when the gesture went wrong.
    pub hint: Option<&'static str>,
}

/// Where the seconds of the hold go (`stick_hold` is the user's).
const HOLD: &str = "{hold}";

pub(crate) const fn lesson(lesson: Lesson, language: Language) -> LessonText {
    let spanish = matches!(language, Language::Spanish);
    match (lesson, spanish) {
        (Lesson::Menu, true) => LessonText {
            title: "Menú de SnailXR",
            line: "Mantén pulsado el stick derecho {hold} para abrirlo.",
            then: Some((
                None,
                "Mantén pulsado el stick derecho {hold} para cerrarlo.",
            )),
            note: None,
            hint: Some("Pulsación demasiado corta. Mantén hasta completar el aro."),
        },
        (Lesson::Menu, false) => LessonText {
            title: "SnailXR menu",
            line: "Hold the right stick down for {hold} to open it.",
            then: Some((None, "Hold the right stick down for {hold} to close it.")),
            note: None,
            hint: Some("Press too short. Hold until the ring is complete."),
        },
        (Lesson::Monitor, true) => LessonText {
            title: "Monitor del PC",
            line: "Pulsa ≡ una vez para mostrarlo u ocultarlo. Disponible dentro de un juego.",
            then: None,
            note: None,
            hint: Some("Pulsación demasiado larga. Pulsa y suelta."),
        },
        (Lesson::Monitor, false) => LessonText {
            title: "PC monitor",
            line: "Press ≡ once to show or hide it. Available inside a game.",
            then: None,
            note: None,
            hint: Some("Press too long. Press and release."),
        },
        (Lesson::Move, true) => LessonText {
            title: "Mover la pantalla",
            line: "Apunta a la pantalla, mantén el botón lateral y mueve el mando.",
            then: Some((
                Some("Distancia y tamaño"),
                "Con el botón lateral pulsado, mueve el stick: arriba o abajo cambia la \
                 distancia; a los lados, el tamaño.",
            )),
            note: None,
            hint: None,
        },
        (Lesson::Move, false) => LessonText {
            title: "Move the screen",
            line: "Point at the screen, hold the side button and move the controller.",
            then: Some((
                Some("Distance and size"),
                "With the side button held, move the stick: up or down changes the distance; \
                 sideways, the size.",
            )),
            note: None,
            hint: None,
        },
        (Lesson::Workspaces, true) => LessonText {
            title: "Cambiar de escritorio",
            line: "Apunta al borde derecho de la pantalla y mantén el láser sobre un número.",
            then: None,
            note: Some("Función activada. Se desactiva en el menú."),
            hint: None,
        },
        (Lesson::Workspaces, false) => LessonText {
            title: "Switch workspace",
            line: "Point at the right edge of the screen and keep the laser on a number.",
            then: None,
            note: Some("Feature turned on. Turn it off in the menu."),
            hint: None,
        },
        (Lesson::Typing, true) => LessonText {
            title: "Escritura rápida",
            line: "Pulsa el lápiz del teclado con el gatillo para activarla.",
            then: Some((
                None,
                "Apunta a una letra para escribirla, sin usar el gatillo. Escribe 4 letras.",
            )),
            note: Some("Función activada. Se desactiva con el mismo lápiz."),
            hint: None,
        },
        (Lesson::Typing, false) => LessonText {
            title: "Fast typing",
            line: "Press the pencil on the keyboard with the trigger to turn it on.",
            then: Some((
                None,
                "Point at a letter to type it, without the trigger. Type 4 letters.",
            )),
            note: Some("Feature turned on. The same pencil turns it off."),
            hint: None,
        },
        (Lesson::Space, true) => LessonText {
            title: "Mover el espacio",
            line: "Mantén pulsado ≡ y mueve la mano izquierda.",
            then: Some((None, "Pulsa ≡ dos veces para volver a la posición inicial.")),
            note: None,
            hint: Some("Pulsación demasiado corta. Mantén ≡ mientras mueves la mano."),
        },
        (Lesson::Space, false) => LessonText {
            title: "Move the space",
            line: "Hold ≡ and move your left hand.",
            then: Some((None, "Press ≡ twice to return to the starting position.")),
            note: None,
            hint: Some("Press too short. Hold ≡ while you move your hand."),
        },
        (Lesson::Zen, true) => LessonText {
            title: "Modo zen",
            line: "Pulsa el stick derecho una vez para ocultar el juego.",
            then: Some((
                None,
                "Pulsa con el gatillo la burbuja junto a la pantalla para activar el modo zen.",
            )),
            note: None,
            hint: Some("Pulsación demasiado larga. Pulsa y suelta."),
        },
        (Lesson::Zen, false) => LessonText {
            title: "Zen mode",
            line: "Press the right stick once to hide the game.",
            then: Some((
                None,
                "Press the bubble next to the screen with the trigger to turn on zen mode.",
            )),
            note: None,
            hint: Some("Press too long. Press and release."),
        },
    }
}

/// Everything the guide says outside the lessons.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Word {
    WelcomeTitle,
    WelcomeLine,
    EndTitle,
    EndLine,
    /// The user has no controller in either hand.
    TakeControllers,
    Start,
    LeaveGuide,
    Skip,
    Close,
    LabelMenu,
    LabelMenuDoes,
    LabelGrip,
    LabelGripDoes,
    LabelStick,
    LabelStickDoes,
}

impl Word {
    pub(crate) const fn text(self, language: Language) -> &'static str {
        let (english, spanish) = match self {
            Self::WelcomeTitle => ("Controller guide", "Guía de mandos"),
            Self::WelcomeLine => (
                "7 functions, 1 minute. The see-through controller shows the gesture; \
                 repeat it with yours.",
                "7 funciones, 1 minuto. El mando translúcido muestra el gesto; \
                 repítelo con el tuyo.",
            ),
            Self::EndTitle => ("Guide complete", "Guía completada"),
            Self::EndLine => (
                "To repeat it: System › Controllers › Controller guide.",
                "Para repetirla: Sistema › Mandos › Guía de mandos.",
            ),
            Self::TakeControllers => (
                "Pick up the controllers to continue.",
                "Toma los mandos para continuar.",
            ),
            Self::Start => ("Start", "Empezar"),
            Self::LeaveGuide => ("Skip guide", "Omitir guía"),
            Self::Skip => ("Skip", "Omitir"),
            Self::Close => ("Close", "Cerrar"),
            Self::LabelMenu => ("≡ button", "Botón ≡"),
            Self::LabelMenuDoes => (
                "Press: monitor. Hold: move the space.",
                "Pulsar: monitor. Mantener: mover el espacio.",
            ),
            Self::LabelGrip => ("Side button", "Botón lateral"),
            Self::LabelGripDoes => ("Hold: move the screen.", "Mantener: mover la pantalla."),
            Self::LabelStick => ("Right stick", "Stick derecho"),
            Self::LabelStickDoes => (
                "Hold: menu. Press: hide the game.",
                "Mantener: menú. Pulsar: ocultar el juego.",
            ),
        };
        if matches!(language, Language::Spanish) {
            spanish
        } else {
            english
        }
    }
}

/// The short label on the guide's controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tag {
    Hold,
    Press,
    PressTwice,
    HoldHere,
    Trigger,
}

impl Tag {
    pub(crate) const fn text(self, language: Language) -> &'static str {
        let (english, spanish) = match self {
            Self::Hold => ("Hold", "Mantener"),
            Self::Press => ("Press", "Pulsar"),
            Self::PressTwice => ("Press twice", "Pulsar 2 veces"),
            Self::HoldHere => ("Hold here", "Mantener aquí"),
            Self::Trigger => ("Trigger", "Gatillo"),
        };
        if matches!(language, Language::Spanish) {
            spanish
        } else {
            english
        }
    }
}

/// `text` with the user's own hold time in place of its mark.
pub(crate) fn with_hold(text: &str, seconds: f32, language: Language) -> String {
    if !text.contains(HOLD) {
        return text.to_owned();
    }
    let spanish = matches!(language, Language::Spanish);
    let tenths = (seconds * 10.0).round() as u32;
    let unit = match (tenths == 10, spanish) {
        (true, true) => "segundo",
        (false, true) => "segundos",
        (true, false) => "second",
        (false, false) => "seconds",
    };
    let number = match (tenths / 10, tenths % 10) {
        (whole, 0) => whole.to_string(),
        (whole, part) => format!("{whole}{}{part}", if spanish { ',' } else { '.' }),
    };
    text.replace(HOLD, &format!("{number} {unit}"))
}
