use super::*;

const START: SystemTime = SystemTime::UNIX_EPOCH;

/// A freeze with a clock that only moves when told, looked at every 5 s.
struct Bench {
    freeze: Freeze,
    now: Instant,
    question: bool,
    working: Vec<(String, SystemTime)>,
    told: Vec<Alert>,
}

impl Bench {
    fn new(working: usize) -> Self {
        Self {
            freeze: Freeze::default(),
            now: Instant::now(),
            question: false,
            working: (0..working).map(|i| (format!("s{i}"), START)).collect(),
            told: Vec::new(),
        }
    }

    /// Let time pass. `checks` is what a count finds.
    fn pass(&mut self, secs: u64, checks: Option<usize>) -> usize {
        let mut counts = 0;
        for _ in 0..secs / 5 {
            self.now += Duration::from_secs(5);
            let new = self.freeze.look(self.question, &self.working, self.now);
            self.told.extend(new);
            if self.freeze.start_count(self.now) {
                counts += 1;
                self.told.extend(self.freeze.counted(checks, self.now));
            }
        }
        counts
    }

    fn busy(&mut self, sessions: std::ops::Range<usize>) {
        for s in &mut self.working[sessions] {
            s.1 += Duration::from_secs(1);
        }
    }
}

#[test]
fn a_question_is_announced_after_a_minute_and_once() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(60, Some(0));
    assert_eq!(b.freeze.alert(), None);
    assert!(b.freeze.holds(), "starts wait from the first look");
    b.pass(5, Some(0));
    assert_eq!(b.freeze.alert(), Some(Alert::Question));
    b.pass(2_520, Some(0));
    assert_eq!(b.told, [Alert::Question]);
}

#[test]
fn a_question_answered_quickly_leaves_nothing_behind() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(30, Some(0));
    b.question = false;
    assert_eq!(b.pass(300, Some(900)), 0, "no reason to read the log");
    assert!(b.told.is_empty() && !b.freeze.holds());
}

#[test]
fn a_calm_count_after_the_answer_lets_sessions_start() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, Some(0));
    b.question = false;
    b.pass(5, Some(0));
    assert_eq!(b.freeze.alert(), None, "the banner goes with the question");
    assert!(b.freeze.holds(), "a flood may be beginning");
    assert_eq!(b.pass(60, Some(2)), 1, "one calm count is enough");
    assert!(!b.freeze.holds());
}

/// As on 28 December 2026: the answer, then a flood, then calm.
#[test]
fn a_flood_after_the_answer_is_announced_and_ends() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, Some(0));
    b.question = false;
    b.pass(60, Some(750));
    assert_eq!(b.freeze.alert(), None, "not a flood yet");
    assert!(b.freeze.holds());
    b.pass(60, Some(750));
    let flood = Alert::Flood { per_second: 75 };
    assert_eq!(b.freeze.alert(), Some(flood));
    // Another number is the same flood.
    b.pass(60, Some(440));
    assert_eq!(b.told, [Alert::Question, flood]);
    b.pass(20, Some(0));
    assert_eq!(b.freeze.alert(), None);
    assert!(!b.freeze.holds());
}

/// The night after: 50 seconds of many checks and no freeze.
#[test]
fn a_short_burst_after_an_answer_is_no_flood() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, Some(0));
    b.question = false;
    b.pass(50, Some(884));
    b.pass(60, Some(5));
    assert_eq!(b.told, [Alert::Question]);
    assert!(!b.freeze.holds());
}

#[test]
fn checks_that_cannot_be_counted_are_neither_flood_nor_calm() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, None);
    b.question = false;
    b.pass(120, None);
    assert!(b.freeze.holds(), "unknown is not calm");
    b.pass(120, None);
    assert!(!b.freeze.holds(), "but not for ever");
    assert_eq!(b.told, [Alert::Question]);

    // A flood stays while the log is unreadable, for a while.
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, Some(0));
    b.question = false;
    b.pass(120, Some(750));
    b.pass(240, None);
    assert!(matches!(b.freeze.alert(), Some(Alert::Flood { .. })));
    b.pass(120, None);
    assert_eq!(b.freeze.alert(), None);
}

#[test]
fn many_silent_sessions_are_announced() {
    let mut b = Bench::new(6);
    b.pass(300, Some(0));
    assert_eq!(b.freeze.alert(), None);
    // Two of six go on: four silent are two thirds.
    b.busy(0..2);
    b.pass(5, Some(0));
    let silent = Alert::Silent {
        silent: 4,
        working: 6,
    };
    assert_eq!(b.freeze.alert(), Some(silent));
    assert!(b.freeze.holds());
    // A third one reports: no longer a freeze.
    b.busy(2..3);
    b.pass(5, Some(0));
    assert_eq!(b.freeze.alert(), None);
    assert!(!b.freeze.holds());
    assert_eq!(b.told, [silent]);
}

#[test]
fn a_few_long_builds_raise_nothing() {
    let mut b = Bench::new(3);
    b.pass(3_600, Some(0));
    assert!(b.told.is_empty(), "three silent, nobody else working");
    let mut b = Bench::new(7);
    for _ in 0..120 {
        b.pass(30, Some(0));
        b.busy(0..3);
    }
    assert!(b.told.is_empty(), "four of seven is under two thirds");
}

/// The clock used stops while the Mac sleeps, so only the time a session
/// last reported moves on, not the silence.
#[test]
fn sleeping_is_not_silence() {
    let mut b = Bench::new(5);
    for s in &mut b.working {
        s.1 = START + Duration::from_secs(1);
    }
    b.pass(10, Some(0));
    // Hours pass on the wall, seconds on this clock.
    b.pass(10, Some(0));
    assert_eq!(b.freeze.quiet.silent, 0);
    // A session that stops working and starts again begins anew.
    b.pass(270, Some(0));
    let all = std::mem::take(&mut b.working);
    b.pass(5, Some(0));
    b.working = all;
    b.pass(290, Some(0));
    assert!(b.told.is_empty());
}

#[test]
fn silence_right_after_an_answer_is_recovery() {
    let mut b = Bench::new(6);
    b.question = true;
    b.pass(400, Some(0));
    assert_eq!(b.told, [Alert::Question], "one message for one freeze");
    b.question = false;
    b.pass(170, Some(0));
    assert_eq!(b.freeze.alert(), None);
    assert!(!b.freeze.holds());
    b.pass(20, Some(0));
    assert!(
        matches!(b.freeze.alert(), Some(Alert::Silent { .. })),
        "they did not come back"
    );
}

#[test]
fn a_flood_is_looked_for_while_sessions_are_silent() {
    let mut b = Bench::new(6);
    assert_eq!(b.pass(290, Some(750)), 0);
    b.pass(100, Some(750));
    assert!(matches!(
        b.told[..],
        [Alert::Silent { .. }, Alert::Flood { .. }]
    ));
}

#[test]
fn counts_do_not_overlap_or_crowd() {
    let mut b = Bench::new(6);
    b.pass(305, Some(0));
    b.now += COUNT_EVERY;
    b.freeze.look(false, &b.working, b.now);
    assert!(b.freeze.start_count(b.now));
    b.now += COUNT_EVERY * 4;
    assert!(!b.freeze.start_count(b.now), "the last one is not back");
    b.freeze.counted(Some(0), b.now);
    assert!(b.freeze.start_count(b.now));
    b.freeze.counted(Some(0), b.now);
    assert!(!b.freeze.start_count(b.now), "too soon");
}

#[test]
fn starting_anyway_lasts_until_something_else_is_wrong() {
    let mut b = Bench::new(0);
    b.question = true;
    b.pass(120, Some(0));
    b.freeze.dismiss();
    b.pass(600, Some(0));
    assert_eq!(b.freeze.alert(), None);
    assert!(!b.freeze.holds());
    b.question = false;
    b.pass(150, Some(750));
    assert!(matches!(b.freeze.alert(), Some(Alert::Flood { .. })));
    assert!(b.freeze.holds());
}

#[test]
fn messages_name_what_they_mean() {
    let silent = Alert::Silent {
        silent: 7,
        working: 8,
    };
    assert!(silent
        .body()
        .starts_with("7 of 8 working sessions reported nothing for 5 minutes."));
    let flood = Alert::Flood { per_second: 44 }.body();
    assert!(flood.contains("44"));
    assert!(
        flood.ends_with("If it lasts more than ten minutes, save your work and restart the Mac.")
    );
    assert_ne!(silent.title(), Alert::Question.title());
}
