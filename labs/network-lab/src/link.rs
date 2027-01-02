//! Bad networks that repeat exactly (N4).
//!
//! A [`Link`] is one direction of a network in virtual time: it is asked when
//! a datagram sent at `now` arrives, if it does. It never sleeps and never
//! reads a clock, so the same profile and seed give the same answer on any
//! machine. The profiles are models, not recordings: loss comes in runs
//! (Gilbert-Elliott), the bottleneck has a queue that adds delay before it
//! drops, and order is kept, as Wi-Fi does with its block acknowledgements.

/// UDP, IPv4 and Ethernet bytes that also take airtime.
const OVERHEAD_BYTES: u64 = 46;

/// A change of the bottleneck during the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RateStep {
    pub at_ms: u64,
    pub mbps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LinkProfile {
    pub name: &'static str,
    pub description: &'static str,
    /// Bottleneck over time; the first step starts at zero. The list repeats
    /// every `repeat_ms` when that is not zero.
    pub rate: &'static [RateStep],
    pub repeat_ms: u64,
    /// One way, without queueing.
    pub base_delay_us: u64,
    /// Extra delay, uniform up to this.
    pub jitter_us: u64,
    /// A datagram that would queue longer than this is dropped.
    pub queue_ms: u64,
    /// Chance per datagram, in ppm, of entering and of leaving a bad run.
    pub enter_bad_ppm: u32,
    pub leave_bad_ppm: u32,
    /// Loss in ppm outside and inside a bad run.
    pub good_loss_ppm: u32,
    pub bad_loss_ppm: u32,
}

const CLEAN: LinkProfile = LinkProfile {
    name: "limpia",
    description: "Wi-Fi 6 near the router, nothing lost",
    rate: &[RateStep {
        at_ms: 0,
        mbps: 900,
    }],
    repeat_ms: 0,
    base_delay_us: 800,
    jitter_us: 300,
    queue_ms: 60,
    enter_bad_ppm: 0,
    leave_bad_ppm: 1_000_000,
    good_loss_ppm: 0,
    bad_loss_ppm: 0,
};

/// Every profile. New ones go at the end; numbers of old ones do not change,
/// so results stay comparable.
pub const PROFILES: &[LinkProfile] = &[
    CLEAN,
    LinkProfile {
        name: "perdida-1",
        description: "1 % lost, one datagram at a time",
        good_loss_ppm: 10_000,
        ..CLEAN
    },
    LinkProfile {
        name: "rafagas",
        description: "1 % lost, in runs of about 10 datagrams",
        rate: &[RateStep {
            at_ms: 0,
            mbps: 600,
        }],
        enter_bad_ppm: 1_250,
        leave_bad_ppm: 100_000,
        bad_loss_ppm: 800_000,
        ..CLEAN
    },
    LinkProfile {
        name: "lejos",
        description: "far from the router: slow, 8 ms round trip, 2 % lost",
        rate: &[RateStep {
            at_ms: 0,
            mbps: 200,
        }],
        base_delay_us: 4_000,
        jitter_us: 1_500,
        enter_bad_ppm: 4_000,
        leave_bad_ppm: 200_000,
        good_loss_ppm: 5_000,
        bad_loss_ppm: 800_000,
        ..CLEAN
    },
    LinkProfile {
        name: "congestion",
        description: "someone downloads for 4 s of every 10: 300 to 45 Mbps",
        rate: &[
            RateStep {
                at_ms: 0,
                mbps: 300,
            },
            RateStep {
                at_ms: 3_000,
                mbps: 45,
            },
            RateStep {
                at_ms: 7_000,
                mbps: 300,
            },
        ],
        repeat_ms: 10_000,
        ..CLEAN
    },
    // The steps of the benchmark of 2026-12-31: good for 3 s, then the limit.
    narrow("ancho-150", &[GOOD_START, step(150)]),
    narrow("ancho-110", &[GOOD_START, step(110)]),
    narrow("ancho-60", &[GOOD_START, step(60)]),
    narrow("ancho-30", &[GOOD_START, step(30)]),
    narrow("ancho-90", &[GOOD_START, step(90)]),
    narrow("ancho-10", &[GOOD_START, step(10)]),
    LinkProfile {
        name: "va-y-viene",
        description: "40 Mbps for 2 s of every 5",
        repeat_ms: 5_000,
        ..narrow("", &[GOOD_START, step(40)])
    },
    LinkProfile {
        name: "corte",
        description: "300 ms of almost nothing every 5 s, as a radio scan",
        rate: &[
            RateStep {
                at_ms: 0,
                mbps: 900,
            },
            RateStep {
                at_ms: 4_000,
                mbps: 1,
            },
            RateStep {
                at_ms: 4_300,
                mbps: 900,
            },
        ],
        repeat_ms: 5_000,
        queue_ms: 400,
        ..CLEAN
    },
    LinkProfile {
        name: "retraso-60",
        description: "60 ms away, but wide",
        base_delay_us: 60_000,
        ..CLEAN
    },
    LinkProfile {
        name: "perdida-2",
        description: "2 % lost, one datagram at a time",
        good_loss_ppm: 20_000,
        ..CLEAN
    },
    LinkProfile {
        name: "perdida-5",
        description: "5 % lost, one datagram at a time",
        good_loss_ppm: 50_000,
        ..CLEAN
    },
    LinkProfile {
        name: "prueba-20",
        description: "the headset test of 2027-01-01: 20 Mbps for 30 s, then good again",
        rate: &[
            GOOD_START,
            step(20),
            RateStep {
                at_ms: 33_000,
                mbps: 900,
            },
        ],
        queue_ms: 100,
        ..CLEAN
    },
];

const GOOD_START: RateStep = RateStep {
    at_ms: 0,
    mbps: 900,
};

const fn step(mbps: u32) -> RateStep {
    RateStep { at_ms: 3_000, mbps }
}

const fn narrow(name: &'static str, rate: &'static [RateStep]) -> LinkProfile {
    LinkProfile {
        name,
        description: "3 s of good network, then a limit with a long queue",
        rate,
        queue_ms: 120,
        ..CLEAN
    }
}

pub fn profile(name: &str) -> Option<LinkProfile> {
    PROFILES
        .iter()
        .copied()
        .find(|profile| profile.name == name)
}

/// SplitMix64: small, seedable, and the same everywhere.
#[derive(Clone, Debug)]
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn chance(&mut self, ppm: u32) -> bool {
        self.next() % 1_000_000 < u64::from(ppm)
    }

    fn below(&mut self, limit: u64) -> u64 {
        if limit == 0 {
            0
        } else {
            self.next() % limit
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LinkReport {
    pub sent: u64,
    pub sent_bytes: u64,
    pub lost_on_air: u64,
    pub dropped_by_queue: u64,
}

#[derive(Clone, Debug)]
pub struct Link {
    profile: LinkProfile,
    random: Random,
    bad: bool,
    free_at_ns: u64,
    last_arrival_ns: u64,
    report: LinkReport,
}

impl Link {
    pub fn new(profile: LinkProfile, seed: u64) -> Self {
        Self {
            profile,
            random: Random(seed),
            bad: false,
            free_at_ns: 0,
            last_arrival_ns: 0,
            report: LinkReport::default(),
        }
    }

    pub fn report(&self) -> LinkReport {
        self.report
    }

    /// Bottleneck at `now_ns`, in Mbps.
    pub fn rate_mbps(&self, now_ns: u64) -> u32 {
        let mut ms = now_ns / 1_000_000;
        if self.profile.repeat_ms > 0 {
            ms %= self.profile.repeat_ms;
        }
        self.profile
            .rate
            .iter()
            .rev()
            .find(|step| step.at_ms <= ms)
            .or(self.profile.rate.first())
            .map_or(1, |step| step.mbps.max(1))
    }

    /// When a datagram of `bytes` sent at `now_ns` arrives; `None` if it is
    /// lost. Calls go in the order of `now_ns`.
    pub fn send(&mut self, now_ns: u64, bytes: usize) -> Option<u64> {
        let bytes = bytes as u64 + OVERHEAD_BYTES;
        self.report.sent += 1;
        self.report.sent_bytes += bytes;
        // Always the same number of draws, so a change in one profile field
        // does not reshuffle the rest of the run.
        let (enter, leave) = (
            self.random.chance(self.profile.enter_bad_ppm),
            self.random.chance(self.profile.leave_bad_ppm),
        );
        self.bad = if self.bad { !leave } else { enter };
        let lost = self.random.chance(if self.bad {
            self.profile.bad_loss_ppm
        } else {
            self.profile.good_loss_ppm
        });
        let jitter = self.random.below(self.profile.jitter_us * 1_000);

        let start = self.free_at_ns.max(now_ns);
        if start - now_ns > self.profile.queue_ms * 1_000_000 {
            self.report.dropped_by_queue += 1;
            return None;
        }
        self.free_at_ns = start + bytes * 8_000 / u64::from(self.rate_mbps(start));
        if lost {
            self.report.lost_on_air += 1;
            return None;
        }
        let arrival = self.free_at_ns + self.profile.base_delay_us * 1_000 + jitter;
        self.last_arrival_ns = self.last_arrival_ns.max(arrival);
        Some(self.last_arrival_ns)
    }
}

/// What ten seconds of 72 fps video of `mbps` look like through `profile`:
/// one line for people, ending in a fingerprint of every arrival.
pub fn describe(profile: LinkProfile, seed: u64, mbps: u64) -> String {
    const FRAMES: u64 = 720;
    const DATAGRAM: usize = 1_400;
    let per_frame = (mbps * 1_000_000 / 8 / 72).div_ceil(DATAGRAM as u64).max(1);
    let mut link = Link::new(profile, seed);
    let (mut delays, mut whole, mut fingerprint) = (Vec::new(), 0_u64, 0xcbf2_9ce4_8422_2325_u64);
    for frame in 0..FRAMES {
        let mut complete = true;
        for packet in 0..per_frame {
            let sent = frame * 1_000_000_000 / 72 + packet * 2_000_000 / per_frame;
            let arrival = link.send(sent, DATAGRAM);
            fingerprint =
                (fingerprint ^ arrival.unwrap_or(u64::MAX)).wrapping_mul(0x0000_0100_0000_01b3);
            match arrival {
                Some(at) => delays.push(at - sent),
                None => complete = false,
            }
        }
        whole += u64::from(complete);
    }
    delays.sort_unstable();
    let at = |percent: usize| {
        delays
            .get(delays.len().saturating_sub(1) * percent / 100)
            .map_or(0.0, |ns| *ns as f64 / 1e6)
    };
    let report = link.report();
    format!(
        "{:<11} lost={:.2}% queue_drop={:.2}% frames_whole={whole}/{FRAMES} delay_ms p50={:.2} p95={:.2} p99={:.2} id={fingerprint:016x}",
        profile.name,
        report.lost_on_air as f64 * 100.0 / report.sent as f64,
        report.dropped_by_queue as f64 * 100.0 / report.sent as f64,
        at(50),
        at(95),
        at(99),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loss(name: &str) -> f64 {
        let mut link = Link::new(profile(name).unwrap(), 7);
        for packet in 0..200_000_u64 {
            link.send(packet * 100_000, 1_400);
        }
        link.report().lost_on_air as f64 / 200_000.0
    }

    #[test]
    fn the_same_seed_repeats_and_another_does_not() {
        for profile in PROFILES {
            assert_eq!(describe(*profile, 7, 55), describe(*profile, 7, 55));
            assert_ne!(describe(*profile, 7, 55), describe(*profile, 8, 55));
        }
    }

    #[test]
    fn profiles_lose_what_they_say() {
        assert_eq!(loss("limpia"), 0.0);
        assert!((0.009..0.011).contains(&loss("perdida-1")));
        assert!((0.007..0.013).contains(&loss("rafagas")));
        assert!((0.015..0.025).contains(&loss("lejos")));
    }

    #[test]
    fn delay_grows_before_the_queue_drops() {
        let mut link = Link::new(profile("congestion").unwrap(), 7);
        // 100 Mbps into 45: the queue fills from second 3.
        let (mut first_drop, mut delay_before) = (None, 0);
        for packet in 0..60_000_u64 {
            let now = packet * 112_000;
            match link.send(now, 1_400) {
                Some(at) if first_drop.is_none() => delay_before = at - now,
                Some(_) => {}
                None => {
                    first_drop.get_or_insert(now / 1_000_000);
                }
            }
        }
        assert!((3_030..3_100).contains(&first_drop.unwrap()));
        assert!(delay_before > 50_000_000);
    }

    #[test]
    fn datagrams_keep_their_order() {
        let mut link = Link::new(profile("lejos").unwrap(), 7);
        let mut last = 0;
        for packet in 0..10_000_u64 {
            if let Some(at) = link.send(packet * 50_000, 1_400) {
                assert!(at >= last && at > packet * 50_000);
                last = at;
            }
        }
    }
}
