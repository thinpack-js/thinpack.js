use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimerKind {
    Timeout,
    Interval,
    Immediate,
}

impl TimerKind {
    pub(crate) const fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Timeout),
            1 => Some(Self::Interval),
            2 => Some(Self::Immediate),
            _ => None,
        }
    }
}

struct TimerEntry {
    kind: TimerKind,
    delay: Duration,
    due: Option<Instant>,
    refed: bool,
}

/// Backend-owned scheduling metadata; callbacks stay in the JS-side map.
#[derive(Default)]
pub(crate) struct TimerStore {
    next_id: u32,
    timers: HashMap<u32, TimerEntry>,
    immediates: VecDeque<u32>,
}

impl TimerStore {
    pub(crate) fn schedule(&mut self, kind: TimerKind, delay_ms: u32, refed: bool) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("timer id space exhausted");
        let delay = Duration::from_millis(u64::from(delay_ms));
        let entry = match kind {
            TimerKind::Timeout | TimerKind::Interval => TimerEntry {
                kind,
                delay,
                due: Some(Instant::now() + delay),
                refed,
            },
            TimerKind::Immediate => TimerEntry {
                kind,
                delay: Duration::ZERO,
                due: None,
                refed,
            },
        };
        self.timers.insert(id, entry);
        if kind == TimerKind::Immediate {
            self.immediates.push_back(id);
        }
        id
    }

    pub(crate) fn clear(&mut self, id: u32) -> bool {
        match self.timers.remove(&id) {
            Some(entry) => {
                if entry.kind == TimerKind::Immediate {
                    self.immediates.retain(|queued| *queued != id);
                }
                true
            }
            None => false,
        }
    }

    pub(crate) fn set_refed(&mut self, id: u32, refed: bool) -> bool {
        match self.timers.get_mut(&id) {
            Some(entry) => {
                entry.refed = refed;
                true
            }
            None => false,
        }
    }

    pub(crate) fn has_ref(&self, id: u32) -> bool {
        self.timers.get(&id).is_some_and(|entry| entry.refed)
    }

    pub(crate) fn refresh(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        match entry.kind {
            TimerKind::Timeout | TimerKind::Interval => {
                entry.due = Some(Instant::now() + entry.delay);
                true
            }
            TimerKind::Immediate => false,
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.timers.values().filter_map(|entry| entry.due).min()
    }

    pub(crate) fn has_refed(&self) -> bool {
        self.timers.values().any(|entry| entry.refed)
    }

    pub(crate) fn take_due_timer(&mut self, now: Instant) -> Option<(u32, bool)> {
        let (id, _) = self
            .timers
            .iter()
            .filter_map(|(id, entry)| {
                let due = entry.due?;
                (due <= now).then_some((*id, due))
            })
            .min_by_key(|(id, due)| (*due, *id))?;
        let repeating = match self.timers.get(&id)?.kind {
            TimerKind::Timeout => false,
            TimerKind::Interval => true,
            TimerKind::Immediate => return None,
        };
        if repeating {
            let delay = self.timers.get(&id)?.delay;
            let entry = self.timers.get_mut(&id)?;
            let base = Instant::now().max(now);
            entry.due = Some(base + delay);
        } else {
            self.timers.remove(&id);
        }
        Some((id, repeating))
    }

    pub(crate) fn take_immediate(&mut self) -> Option<u32> {
        while let Some(id) = self.immediates.pop_front() {
            if let Some(entry) = self.timers.get(&id)
                && entry.kind == TimerKind::Immediate
            {
                self.timers.remove(&id);
                return Some(id);
            }
        }
        None
    }
}
