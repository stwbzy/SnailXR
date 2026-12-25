//! The quick VR game launcher (`v0.30`, `GAME_LAUNCHER_V1`): the PC lists the
//! last VR games with their icons, and the headset opens one by its id.

use crate::types::Sequence;

/// Most games one [`GameList`] carries.
pub const MAX_GAMES: usize = 3;
/// Longest game name, UTF-8.
pub const MAX_GAME_NAME_BYTES: usize = 64;
/// Largest icon (PNG).
pub const MAX_GAME_ICON_BYTES: usize = 64 * 1024;
/// Icon bytes in every [`GameIcon`] but the last one.
pub const GAME_ICON_CHUNK_BYTES: usize = 480;

/// One game of a [`GameList`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GameEntry<'a> {
    /// Steam app id, never 0.
    pub app_id: u32,
    /// [`game_icon_hash`] of its icon; 0 without one.
    pub icon: u64,
    /// Minutes since it was last played, when the list was sent.
    pub minutes_ago: u32,
    /// Name to show: 1 to [`MAX_GAME_NAME_BYTES`] bytes, no control characters.
    pub name: &'a str,
}

/// The PC's last VR games, newest first. Sent on connecting and on any change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameList<'a> {
    /// Control sequence.
    pub sequence: Sequence,
    /// A VR game is connected to the PC now, so none can be opened.
    pub vr_active: bool,
    /// Used entries of `entries`, `0..=MAX_GAMES`.
    pub count: u8,
    /// The games; unused slots stay default.
    pub entries: [GameEntry<'a>; MAX_GAMES],
}

impl<'a> GameList<'a> {
    /// The used entries.
    pub fn games(&self) -> &[GameEntry<'a>] {
        &self.entries[..usize::from(self.count).min(MAX_GAMES)]
    }
}

/// One piece of an icon the headset asked for. They go in order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameIcon<'a> {
    /// Control sequence.
    pub sequence: Sequence,
    /// [`game_icon_hash`] of the whole PNG.
    pub icon: u64,
    /// Size of the whole PNG, `1..=MAX_GAME_ICON_BYTES`.
    pub total_bytes: u32,
    /// Where `data` goes: a multiple of [`GAME_ICON_CHUNK_BYTES`].
    pub offset: u32,
    /// [`GAME_ICON_CHUNK_BYTES`] bytes, or what is left of the PNG.
    pub data: &'a [u8],
}

/// What the headset asks of the launcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameAction {
    /// Send the icon with this hash.
    Icon(u64),
    /// Open the listed game with this app id in VR.
    Launch(u32),
}

/// Request from the headset. A launch is always answered with a
/// [`GameLaunchStatus`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameRequest {
    /// Control sequence.
    pub sequence: Sequence,
    /// What to do.
    pub action: GameAction,
}

/// Why a game did not open in VR.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum GameLaunchFailure {
    /// Steam could not be run.
    Steam = 1,
    /// Steam took the order and the game never started.
    NotStarted = 2,
    /// The game runs, but not in VR.
    NotInVr = 3,
    /// Another VR game is open.
    OtherGame = 4,
    /// The game is no longer one of the listed ones.
    NotListed = 5,
}

impl GameLaunchFailure {
    pub(crate) const fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Steam),
            2 => Some(Self::NotStarted),
            3 => Some(Self::NotInVr),
            4 => Some(Self::OtherGame),
            5 => Some(Self::NotListed),
            _ => None,
        }
    }
}

/// What became of the last order to open a game.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GameLaunchState {
    /// Nothing was asked for, or that game was closed.
    #[default]
    Idle,
    /// Steam took the order; the game is not in VR yet.
    Opening(u32),
    /// The game connected to SnailXR.
    Open(u32),
    /// It did not open; it can be asked for again.
    Failed(u32, GameLaunchFailure),
}

/// Launch state from the PC, on any change and after every launch request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameLaunchStatus {
    /// Control sequence.
    pub sequence: Sequence,
    /// The state.
    pub state: GameLaunchState,
}

/// Name of an icon on the wire: 64-bit FNV-1a of its PNG, never 0. It tells
/// icons apart and catches a broken transfer; it is not a security check.
pub fn game_icon_hash(png: &[u8]) -> u64 {
    let hash = png.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    });
    hash.max(1)
}
