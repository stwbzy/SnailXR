//! The channel between the bridge (Linux) and the helper (a Windows program in
//! the game's Wine prefix): one ASCII text line per message over the helper's
//! stdin and stdout. Text keeps it readable in logs and needs no framing.
//!
//! Helper to bridge:
//!
//! | Line | Meaning |
//! | --- | --- |
//! | `WAIT <reason>` | no usable sender yet; the helper keeps looking |
//! | `SENDER <w> <h> <dxgi format> <name>` | a texture is open; the helper needs a ring of that size |
//! | `MAPPED <generation>` | the ring of `generation` is mapped; its files may be unlinked |
//! | `FRAME <generation> <slot> <sequence>` | `slot` holds a new picture |
//! | `LOG <text>` | information for the bridge's log |
//!
//! Bridge to helper:
//!
//! | Line | Meaning |
//! | --- | --- |
//! | `RING <generation> <w> <h> <stride> <slots> <path prefix>` | map slot files `<prefix><slot>`; all slots start free |
//! | `FREE <generation> <slot>` | the reader released `slot`; it may be written again |
//! | `QUIT` | exit now (closing stdin means the same) |
//!
//! A slot is written only while free: after `FRAME` it belongs to the reader
//! until `FREE`. Lines of an older generation are ignored.

use std::fmt;

/// Largest picture side accepted on the channel.
pub const MAX_SIDE: u32 = 8192;
/// Most ring slots.
pub const MAX_SLOTS: u32 = 8;
/// Longest line either side sends (paths and names are bounded by Windows).
pub const MAX_LINE: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperMsg {
    Wait {
        reason: String,
    },
    Sender {
        width: u32,
        height: u32,
        format: u32,
        name: String,
    },
    Mapped {
        generation: u32,
    },
    Frame {
        generation: u32,
        slot: u32,
        sequence: u64,
    },
    Log {
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeMsg {
    Ring {
        generation: u32,
        width: u32,
        height: u32,
        stride: u32,
        slots: u32,
        prefix: String,
    },
    Free {
        generation: u32,
        slot: u32,
    },
    Quit,
}

/// Why a line was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

fn err(line: &str, what: &str) -> ParseError {
    let shown: String = line.chars().take(80).collect();
    ParseError(format!("{what}: {shown:?}"))
}

/// Keeps free text on one line.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A line split into `n` space-separated fields and the rest (which may hold
/// spaces).
struct Fields<'a> {
    line: &'a str,
    rest: &'a str,
}

impl<'a> Fields<'a> {
    fn new(line: &'a str) -> Self {
        Self { line, rest: line }
    }

    fn word(&mut self) -> Result<&'a str, ParseError> {
        let rest = self.rest;
        let (word, tail) = rest.split_once(' ').unwrap_or((rest, ""));
        if word.is_empty() {
            return Err(err(self.line, "missing field"));
        }
        self.rest = tail;
        Ok(word)
    }

    fn number<T: std::str::FromStr>(&mut self) -> Result<T, ParseError> {
        let word = self.word()?;
        word.parse().map_err(|_| err(self.line, "bad number"))
    }

    fn rest(&mut self) -> &'a str {
        std::mem::take(&mut self.rest)
    }

    fn end(&self) -> Result<(), ParseError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(err(self.line, "extra fields"))
        }
    }
}

fn check_size(line: &str, width: u32, height: u32) -> Result<(), ParseError> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(err(line, "size out of range"));
    }
    Ok(())
}

impl HelperMsg {
    pub fn encode(&self) -> String {
        match self {
            Self::Wait { reason } => format!("WAIT {}", one_line(reason)),
            Self::Sender {
                width,
                height,
                format,
                name,
            } => {
                format!("SENDER {width} {height} {format} {}", one_line(name))
            }
            Self::Mapped { generation } => format!("MAPPED {generation}"),
            Self::Frame {
                generation,
                slot,
                sequence,
            } => {
                format!("FRAME {generation} {slot} {sequence}")
            }
            Self::Log { text } => format!("LOG {}", one_line(text)),
        }
    }

    pub fn parse(line: &str) -> Result<Self, ParseError> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.len() > MAX_LINE {
            return Err(err(line, "line too long"));
        }
        let mut f = Fields::new(line);
        let msg = match f.word()? {
            "WAIT" => Self::Wait {
                reason: f.rest().to_owned(),
            },
            "SENDER" => {
                let (width, height, format) = (f.number()?, f.number()?, f.number()?);
                check_size(line, width, height)?;
                let name = f.rest().to_owned();
                if name.is_empty() {
                    return Err(err(line, "missing sender name"));
                }
                Self::Sender {
                    width,
                    height,
                    format,
                    name,
                }
            }
            "MAPPED" => Self::Mapped {
                generation: f.number()?,
            },
            "FRAME" => Self::Frame {
                generation: f.number()?,
                slot: f.number()?,
                sequence: f.number()?,
            },
            "LOG" => Self::Log {
                text: f.rest().to_owned(),
            },
            _ => return Err(err(line, "unknown helper message")),
        };
        f.end()?;
        Ok(msg)
    }
}

impl BridgeMsg {
    pub fn encode(&self) -> String {
        match self {
            Self::Ring {
                generation,
                width,
                height,
                stride,
                slots,
                prefix,
            } => {
                format!(
                    "RING {generation} {width} {height} {stride} {slots} {}",
                    one_line(prefix)
                )
            }
            Self::Free { generation, slot } => format!("FREE {generation} {slot}"),
            Self::Quit => "QUIT".to_owned(),
        }
    }

    pub fn parse(line: &str) -> Result<Self, ParseError> {
        let line = line.trim_end_matches(['\r', '\n']);
        if line.len() > MAX_LINE {
            return Err(err(line, "line too long"));
        }
        let mut f = Fields::new(line);
        let msg = match f.word()? {
            "RING" => {
                let generation = f.number()?;
                let (width, height, stride, slots): (u32, u32, u32, u32) =
                    (f.number()?, f.number()?, f.number()?, f.number()?);
                check_size(line, width, height)?;
                if u64::from(stride) < u64::from(width) * 4 {
                    return Err(err(line, "stride smaller than a row"));
                }
                if slots == 0 || slots > MAX_SLOTS {
                    return Err(err(line, "slot count out of range"));
                }
                let prefix = f.rest().to_owned();
                if prefix.is_empty() {
                    return Err(err(line, "missing path prefix"));
                }
                Self::Ring {
                    generation,
                    width,
                    height,
                    stride,
                    slots,
                    prefix,
                }
            }
            "FREE" => Self::Free {
                generation: f.number()?,
                slot: f.number()?,
            },
            "QUIT" => Self::Quit,
            _ => return Err(err(line, "unknown bridge message")),
        };
        f.end()?;
        Ok(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_messages_round_trip() {
        for msg in [
            HelperMsg::Wait {
                reason: "no Spout sender".into(),
            },
            HelperMsg::Sender {
                width: 1920,
                height: 1080,
                format: 28,
                name: "VRC Sender 1".into(),
            },
            HelperMsg::Mapped { generation: 3 },
            HelperMsg::Frame {
                generation: 3,
                slot: 2,
                sequence: u64::MAX,
            },
            HelperMsg::Log {
                text: "opened".into(),
            },
        ] {
            let line = msg.encode();
            assert!(!line.contains('\n'));
            assert_eq!(HelperMsg::parse(&format!("{line}\r\n")).unwrap(), msg);
        }
    }

    #[test]
    fn bridge_messages_round_trip() {
        for msg in [
            BridgeMsg::Ring {
                generation: 1,
                width: 1920,
                height: 1080,
                stride: 7680,
                slots: 4,
                prefix: "Z:\\dev\\shm\\snailxr spout-".into(),
            },
            BridgeMsg::Free {
                generation: 1,
                slot: 0,
            },
            BridgeMsg::Quit,
        ] {
            assert_eq!(BridgeMsg::parse(&msg.encode()).unwrap(), msg);
        }
    }

    #[test]
    fn free_text_stays_on_one_line() {
        let line = HelperMsg::Log {
            text: "a\nb\rc".into(),
        }
        .encode();
        assert_eq!(line, "LOG a b c");
    }

    #[test]
    fn bad_lines_are_rejected() {
        for line in [
            "",
            "HELLO",
            "FRAME 1 2",
            "FRAME 1 2 3 4",
            "FRAME x 2 3",
            "SENDER 0 1080 28 VRC",
            "SENDER 9000 1080 28 VRC",
            "SENDER 1920 1080 28",
            "MAPPED -1",
        ] {
            assert!(HelperMsg::parse(line).is_err(), "{line:?}");
        }
        for line in [
            "RING 1 1920 1080 100 4 Z:\\x",
            "RING 1 1920 1080 7680 0 Z:\\x",
            "RING 1 1920 1080 7680 9 Z:\\x",
            "RING 1 1920 1080 7680 4",
            "FREE 1",
            "QUIT now",
        ] {
            assert!(BridgeMsg::parse(line).is_err(), "{line:?}");
        }
        assert!(HelperMsg::parse(&format!("LOG {}", "x".repeat(MAX_LINE))).is_err());
    }
}
