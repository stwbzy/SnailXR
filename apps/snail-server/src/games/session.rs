//! The launcher as one headset session sees it: what to send next, one
//! message at a time so nothing else on the control channel waits.

use std::collections::VecDeque;
use std::sync::Arc;

use snail_protocol::{
    GameAction, GameEntry, GameIcon, GameLaunchState, GameLaunchStatus, GameList, Message,
    Sequence, GAME_ICON_CHUNK_BYTES, MAX_GAMES,
};

use super::{unix_now, GamesLink, PublishedGame};

/// An icon being sent.
struct Transfer {
    hash: u64,
    png: Arc<[u8]>,
    offset: usize,
}

pub(crate) struct GamesSession {
    link: GamesLink,
    sent_list: Option<u64>,
    sent_launch: Option<u64>,
    games: Vec<PublishedGame>,
    icons: VecDeque<Transfer>,
}

impl GamesSession {
    /// A headset connected: also reads the games again, in the background.
    pub(crate) fn new(link: GamesLink) -> Self {
        link.refresh();
        Self {
            link,
            sent_list: None,
            sent_launch: None,
            games: Vec::new(),
            icons: VecDeque::new(),
        }
    }

    /// Serves a `GameRequest`. Unknown icons are ignored: the list changed
    /// meanwhile and a new one is on its way.
    pub(crate) fn request(&mut self, action: GameAction) {
        match action {
            GameAction::Launch(app_id) => self.link.launch(app_id),
            GameAction::Icon(hash) => {
                if self.icons.iter().any(|transfer| transfer.hash == hash) {
                    return;
                }
                let png = self.games.iter().find_map(|game| {
                    let (known, png) = game.icon.as_ref()?;
                    (*known == hash).then(|| Arc::clone(png))
                });
                if let Some(png) = png {
                    self.icons.push_back(Transfer {
                        hash,
                        png,
                        offset: 0,
                    });
                }
            }
        }
    }

    /// The next message for the headset, if any.
    pub(crate) fn next(&mut self, sequence: Sequence) -> Option<Message<'_>> {
        let (list, launch) = {
            let published = self.link.published();
            let list = (self.sent_list != Some(published.list_revision))
                .then(|| (published.list_revision, published.vr_active));
            if list.is_some() {
                self.games.clone_from(&published.games);
            }
            let launch = (self.sent_launch != Some(published.launch_revision))
                .then_some((published.launch_revision, published.launch));
            (list, launch)
        };
        if let Some((revision, vr_active)) = list {
            self.sent_list = Some(revision);
            let games = &self.games;
            self.icons
                .retain(|transfer| games.iter().any(|game| game.icon_hash() == transfer.hash));
            return Some(Message::GameList(wire_list(
                sequence,
                vr_active,
                games,
                unix_now(),
            )));
        }
        if let Some((revision, state)) = launch {
            let first = self.sent_launch.replace(revision).is_none();
            if !(first && state == GameLaunchState::Idle) {
                return Some(Message::GameLaunchStatus(GameLaunchStatus {
                    sequence,
                    state,
                }));
            }
        }
        if self
            .icons
            .front()
            .is_some_and(|icon| icon.offset >= icon.png.len())
        {
            self.icons.pop_front();
        }
        let icon = self.icons.front_mut()?;
        let start = icon.offset;
        let end = (start + GAME_ICON_CHUNK_BYTES).min(icon.png.len());
        icon.offset = end;
        Some(Message::GameIcon(GameIcon {
            sequence,
            icon: icon.hash,
            total_bytes: icon.png.len() as u32,
            offset: start as u32,
            data: &icon.png[start..end],
        }))
    }
}

fn wire_list(
    sequence: Sequence,
    vr_active: bool,
    games: &[PublishedGame],
    now: u64,
) -> GameList<'_> {
    let mut entries = [GameEntry::default(); MAX_GAMES];
    for (slot, game) in entries.iter_mut().zip(games) {
        *slot = GameEntry {
            app_id: game.app_id,
            icon: game.icon_hash(),
            minutes_ago: u32::try_from(now.saturating_sub(game.last_played) / 60)
                .unwrap_or(u32::MAX),
            name: &game.name,
        };
    }
    GameList {
        sequence,
        vr_active,
        count: games.len().min(MAX_GAMES) as u8,
        entries,
    }
}
