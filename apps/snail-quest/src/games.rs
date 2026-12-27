//! The PC's last VR games on the headset (`GAME_LAUNCHER_V1`): the list and
//! its icons for the menu, and the user's pick for the network worker.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use snail_protocol::{game_icon_hash, GameAction, GameIcon, GameLaunchState, GameList, MAX_GAMES};

/// Icons kept for the next list or session; each is at most 64 KB.
const KEPT_ICONS: usize = 4 * MAX_GAMES;

/// One of the PC's last VR games.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Game {
    pub app_id: u32,
    pub name: String,
    /// When it was last played, as minutes before [`GamesView::listed_at`].
    pub minutes_ago: u32,
    /// Hash of its icon, 0 without one.
    pub icon_hash: u64,
    /// The icon as PNG, once it arrived.
    pub icon: Option<Arc<[u8]>>,
}

/// What the menu draws.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct GamesView {
    /// Changes with anything below.
    pub revision: u64,
    /// Counts the sessions with a launcher, to tell a new connection.
    pub connection: u32,
    /// When this session's last list arrived; `None` before the first.
    pub listed_at: Option<Instant>,
    /// A VR game is connected to the PC, so none can be opened.
    pub vr_active: bool,
    /// Newest first.
    pub games: Vec<Game>,
    pub launch: GameLaunchState,
}

#[derive(Debug, Default)]
struct State {
    available: bool,
    view: GamesView,
    icons: HashMap<u64, Arc<[u8]>>,
    /// Icon being received: hash, size and what arrived.
    incoming: Option<(u64, usize, Vec<u8>)>,
    requests: VecDeque<GameAction>,
}

impl State {
    /// Gives the listed games the icons that are here.
    fn fill_icons(&mut self) {
        for game in &mut self.view.games {
            game.icon = self.icons.get(&game.icon_hash).cloned();
        }
        self.view.revision += 1;
    }
}

/// Shared by the network worker and the menu.
#[derive(Clone, Debug, Default)]
pub(crate) struct GamesHandle(Arc<Mutex<State>>);

impl GamesHandle {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A session started or ended; `available` when it negotiated
    /// `GAME_LAUNCHER_V1`. Icons stay for the next one.
    pub(crate) fn begin_session(&self, available: bool) {
        let mut state = self.lock();
        state.available = available;
        state.incoming = None;
        state.requests.clear();
        state.view = GamesView {
            revision: state.view.revision + 1,
            connection: state.view.connection.wrapping_add(available.into()),
            ..GamesView::default()
        };
    }

    /// The PC's latest list. Asks for the icons that are not here yet.
    pub(crate) fn set_list(&self, list: &GameList<'_>) {
        let mut state = self.lock();
        if !state.available {
            return;
        }
        state.view.listed_at = Some(Instant::now());
        state.view.vr_active = list.vr_active;
        state.view.games = list
            .games()
            .iter()
            .map(|game| Game {
                app_id: game.app_id,
                name: game.name.to_owned(),
                minutes_ago: game.minutes_ago,
                icon_hash: game.icon,
                icon: None,
            })
            .collect();
        if state.icons.len() > KEPT_ICONS {
            state
                .icons
                .retain(|hash, _| list.games().iter().any(|game| game.icon == *hash));
        }
        for game in list.games() {
            let request = GameAction::Icon(game.icon);
            // The PC ignores a request for an icon it is already sending.
            if game.icon != 0
                && !state.icons.contains_key(&game.icon)
                && !state.requests.contains(&request)
            {
                state.requests.push_back(request);
            }
        }
        state.fill_icons();
    }

    /// The next piece of an icon. A broken one is dropped and the game keeps
    /// its initial.
    pub(crate) fn push_icon(&self, piece: &GameIcon<'_>) {
        let mut state = self.lock();
        if !state.available {
            return;
        }
        // Only accept icon chunks for hashes present in the current game list
        // so unsolicited `GameIcon` messages cannot grow `state.icons` without bound.
        if piece.icon == 0
            || !state
                .view
                .games
                .iter()
                .any(|game| game.icon_hash == piece.icon)
        {
            return;
        }
        let total = piece.total_bytes as usize;
        if total == 0 || total > snail_protocol::MAX_GAME_ICON_BYTES {
            state.incoming = None;
            return;
        }
        if piece.offset == 0 {
            state.incoming = Some((piece.icon, total, Vec::with_capacity(total)));
        }
        let complete = match &mut state.incoming {
            Some((hash, size, png))
                if (*hash, *size, png.len()) == (piece.icon, total, piece.offset as usize) =>
            {
                if png.len().saturating_add(piece.data.len()) > *size {
                    state.incoming = None;
                    return;
                }
                png.extend_from_slice(piece.data);
                png.len() == total
            }
            _ => {
                state.incoming = None;
                false
            }
        };
        if !complete {
            return;
        }
        if let Some((hash, _, png)) = state.incoming.take() {
            if game_icon_hash(&png) == hash {
                if state.icons.len() >= KEPT_ICONS && !state.icons.contains_key(&hash) {
                    let active_hashes: Vec<u64> =
                        state.view.games.iter().map(|g| g.icon_hash).collect();
                    state.icons.retain(|h, _| active_hashes.contains(h));
                }
                state.icons.insert(hash, png.into());
                state.fill_icons();
            }
        }
    }

    /// The PC's word on the last launch.
    pub(crate) fn set_launch(&self, launch: GameLaunchState) {
        let mut state = self.lock();
        if state.available && state.view.launch != launch {
            state.view.launch = launch;
            state.view.revision += 1;
        }
    }

    /// Takes the next request for the PC.
    pub(crate) fn take_request(&self) -> Option<GameAction> {
        self.lock().requests.pop_front()
    }

    /// What to draw, when it is not the view with this revision.
    pub(crate) fn view_since(&self, revision: u64) -> Option<GamesView> {
        let state = self.lock();
        (state.view.revision != revision).then(|| state.view.clone())
    }

    /// Changes with the view.
    pub(crate) fn revision(&self) -> u64 {
        self.lock().view.revision
    }

    #[cfg(test)]
    pub(crate) fn view(&self) -> GamesView {
        self.lock().view.clone()
    }

    /// Asks the PC to open a listed game in VR. It shows as opening right
    /// away; the PC corrects that if it refuses.
    pub(crate) fn launch(&self, app_id: u32) -> bool {
        let mut state = self.lock();
        let view = &state.view;
        if view.vr_active
            || matches!(view.launch, GameLaunchState::Opening(_))
            || !view.games.iter().any(|game| game.app_id == app_id)
        {
            return false;
        }
        state.requests.push_back(GameAction::Launch(app_id));
        state.view.launch = GameLaunchState::Opening(app_id);
        state.view.revision += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use snail_protocol::{GameEntry, GameLaunchFailure, Sequence, GAME_ICON_CHUNK_BYTES};

    use super::*;

    fn list(games: &[(u32, u64)]) -> GameList<'static> {
        let mut entries = [GameEntry::default(); MAX_GAMES];
        for (slot, (app_id, icon)) in entries.iter_mut().zip(games) {
            *slot = GameEntry {
                app_id: *app_id,
                icon: *icon,
                minutes_ago: 1,
                name: "Game",
            };
        }
        GameList {
            sequence: Sequence::new(1),
            vr_active: false,
            count: games.len() as u8,
            entries,
        }
    }

    fn send(handle: &GamesHandle, hash: u64, png: &[u8]) {
        for (at, data) in png.chunks(GAME_ICON_CHUNK_BYTES).enumerate() {
            handle.push_icon(&GameIcon {
                sequence: Sequence::new(1),
                icon: hash,
                total_bytes: png.len() as u32,
                offset: (at * GAME_ICON_CHUNK_BYTES) as u32,
                data,
            });
        }
    }

    #[test]
    fn icons_are_asked_for_once_and_kept_between_sessions() {
        let handle = GamesHandle::default();
        handle.set_list(&list(&[(1, 5)]));
        assert!(handle.view().games.is_empty(), "no session");

        let png: Vec<u8> = (0..1000_u32).map(|n| n as u8).collect();
        let hash = game_icon_hash(&png);
        handle.begin_session(true);
        handle.set_list(&list(&[(1, hash), (2, 0), (3, 77)]));
        handle.set_list(&list(&[(1, hash), (2, 0), (3, 77)]));
        assert_eq!(handle.take_request(), Some(GameAction::Icon(hash)));
        assert_eq!(handle.take_request(), Some(GameAction::Icon(77)));
        assert_eq!(handle.take_request(), None);
        send(&handle, hash, &png);
        send(&handle, 77, &png); // Not what its hash says.
        let view = handle.view();
        assert_eq!(view.games[0].icon.as_deref(), Some(&png[..]));
        assert_eq!((&view.games[1].icon, &view.games[2].icon), (&None, &None));

        handle.begin_session(false);
        assert_eq!(
            (handle.view().games.len(), handle.view().connection),
            (0, 1)
        );
        handle.begin_session(true);
        assert_eq!(handle.view().connection, 2);
        handle.set_list(&list(&[(1, hash)]));
        assert_eq!(handle.take_request(), None);
        assert!(handle.view().games[0].icon.is_some());
    }

    #[test]
    fn an_icon_with_a_missing_piece_is_dropped() {
        let handle = GamesHandle::default();
        handle.begin_session(true);
        let png = vec![3; 3 * GAME_ICON_CHUNK_BYTES];
        let hash = game_icon_hash(&png);
        handle.set_list(&list(&[(1, hash)]));
        for piece in [0, 2] {
            handle.push_icon(&GameIcon {
                sequence: Sequence::new(1),
                icon: hash,
                total_bytes: png.len() as u32,
                offset: (piece * GAME_ICON_CHUNK_BYTES) as u32,
                data: &png[..GAME_ICON_CHUNK_BYTES],
            });
        }
        assert_eq!(handle.view().games[0].icon, None);
        send(&handle, hash, &png);
        assert!(handle.view().games[0].icon.is_some());
    }

    #[test]
    fn only_a_listed_game_opens_and_one_at_a_time() {
        let handle = GamesHandle::default();
        handle.begin_session(true);
        handle.set_list(&list(&[(1, 0), (2, 0)]));
        assert!(!handle.launch(3));
        assert!(handle.launch(1));
        assert!(!handle.launch(2), "one is opening");
        assert_eq!(handle.take_request(), Some(GameAction::Launch(1)));
        handle.set_launch(GameLaunchState::Failed(1, GameLaunchFailure::NotInVr));
        assert!(handle.launch(1), "again after a failure");
        handle.set_launch(GameLaunchState::Idle);
        let mut active = list(&[(1, 0)]);
        active.vr_active = true;
        handle.set_list(&active);
        assert!(!handle.launch(1), "a VR game is open");
    }

    #[test]
    fn unsolicited_icons_are_ignored() {
        let handle = GamesHandle::default();
        handle.begin_session(true);
        handle.set_list(&list(&[(1, 111)]));
        let rogue_png = vec![9_u8; 64];
        let rogue_hash = game_icon_hash(&rogue_png);
        assert_ne!(rogue_hash, 111);
        send(&handle, rogue_hash, &rogue_png);
        assert!(handle.lock().icons.is_empty());
    }
}
