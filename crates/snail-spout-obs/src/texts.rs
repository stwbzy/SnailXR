//! What the source says, in Spanish or English (OBS's locale).
#![forbid(unsafe_code)]

/// The strings of one language.
pub struct Texts {
    pub sender: &'static str,
    pub sender_help: &'static str,
    pub fps: &'static str,
    pub fps_obs: &'static str,
    pub keep_alpha: &'static str,
    pub flip_h: &'static str,
    pub flip_v: &'static str,
    pub socket: &'static str,
    pub help: &'static str,
    pub idle: &'static str,
    pub no_bridge: &'static str,
    pub waiting: &'static str,
    pub busy: &'static str,
    pub refused: &'static str,
    /// "{w}x{h}" follows.
    pub receiving: &'static str,
}

pub const ES: Texts = Texts {
    sender: "Emisor Spout",
    sender_help: "Vacío: la cámara de VRChat. Escribe un nombre (por ejemplo VRCSender2) para otro emisor.",
    fps: "Imágenes por segundo",
    fps_obs: "Igual que OBS",
    keep_alpha: "Mantener la transparencia",
    flip_h: "Voltear en horizontal (espejo)",
    flip_v: "Voltear en vertical",
    socket: "Socket del puente (spout.sock)",
    help: "Abre la cámara de VRChat y activa Spout en sus opciones. No hace falta ninguna opción de lanzamiento.",
    idle: "Estado: en pausa (la fuente no se ve).",
    no_bridge: "Estado: no encuentro el puente de SnailXR (snail-spout-bridge).",
    waiting: "Estado: conectado; esperando la cámara Spout de VRChat.",
    busy: "Estado: otra fuente ya está usando la cámara de VRChat.",
    refused: "Estado: el puente rechazó la conexión; mira el registro de OBS.",
    receiving: "Estado: recibiendo",
};

pub const EN: Texts = Texts {
    sender: "Spout sender",
    sender_help:
        "Empty: the VRChat camera. Type a name (for example VRCSender2) for another sender.",
    fps: "Frames per second",
    fps_obs: "Same as OBS",
    keep_alpha: "Keep transparency",
    flip_h: "Flip horizontally (mirror)",
    flip_v: "Flip vertically",
    socket: "Bridge socket (spout.sock)",
    help: "Open the VRChat camera and turn on Spout in its options. No launch options needed.",
    idle: "Status: paused (the source is not visible).",
    no_bridge: "Status: cannot find the SnailXR bridge (snail-spout-bridge).",
    waiting: "Status: connected; waiting for the VRChat Spout camera.",
    busy: "Status: another source is already using the VRChat camera.",
    refused: "Status: the bridge refused the connection; see the OBS log.",
    receiving: "Status: receiving",
};

/// The source's name in the "Add source" menu.
pub fn name_for(locale: &str) -> &'static std::ffi::CStr {
    if is_spanish(locale) {
        c"Cámara de VRChat (SnailXR)"
    } else {
        c"VRChat camera (SnailXR)"
    }
}

/// The strings for OBS's `locale` (such as `es-ES` or `en-US`).
pub fn for_locale(locale: &str) -> &'static Texts {
    if is_spanish(locale) {
        &ES
    } else {
        &EN
    }
}

fn is_spanish(locale: &str) -> bool {
    locale
        .get(..2)
        .is_some_and(|l| l.eq_ignore_ascii_case("es"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_language() {
        assert_eq!(for_locale("es-MX").fps_obs, "Igual que OBS");
        assert_eq!(for_locale("en-US").fps_obs, "Same as OBS");
        assert_eq!(for_locale("").fps_obs, "Same as OBS");
        assert_eq!(name_for("es-ES"), c"Cámara de VRChat (SnailXR)");
        assert_eq!(name_for("de-DE"), c"VRChat camera (SnailXR)");
    }

    #[test]
    fn no_text_holds_a_nul() {
        for t in [&ES, &EN] {
            for s in [
                t.sender,
                t.sender_help,
                t.fps,
                t.fps_obs,
                t.keep_alpha,
                t.flip_h,
                t.flip_v,
                t.socket,
                t.help,
                t.idle,
                t.no_bridge,
                t.waiting,
                t.busy,
                t.refused,
                t.receiving,
            ] {
                assert!(!s.contains('\0'));
            }
        }
    }
}
