use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::{Ctx, Exception, Function, qjs};
use rustc_hash::FxHashMap;

use super::convert::engine_helpers;
use super::error::{RQuickJsError, map_engine_error_recording};
use super::{BridgeHelpers, RQuickJsRuntime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    Timeout,
    Interval,
    Immediate,
}

struct TimerEntry {
    kind: TimerKind,
    delay: Duration,
    due: Option<Instant>,
    refed: bool,
}

/// Engine-side timer/immediate metadata shared with bootstrap bridge closures; callbacks
/// stay in the JS Map so no non-`'static` handles are retained. Borrows span only metadata
/// transitions, keeping callback re-entry into `clearTimeout`/`refresh` safe.
#[derive(Default)]
pub(crate) struct TimerStore {
    next_id: u32,
    timers: FxHashMap<u32, TimerEntry>,
    /// Deadlines ordered by `(due, id)` to keep lookup and expiry O(log N).
    due_order: BTreeSet<(Instant, u32)>,
    /// Number of active timer/immediate entries currently refed for loop liveness.
    refed_count: usize,
    /// FIFO immediate queue; cleared entries are skipped lazily in `take_immediate`.
    immediates: VecDeque<u32>,
}

impl TimerStore {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u32, refed: bool) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("timer id space exhausted");
        let (delay, due) = match kind {
            TimerKind::Timeout | TimerKind::Interval => {
                let delay = Duration::from_millis(u64::from(delay_ms));
                (delay, Some(Instant::now() + delay))
            }
            TimerKind::Immediate => (Duration::ZERO, None),
        };
        if let Some(due) = due {
            self.due_order.insert((due, id));
        }
        if refed {
            self.refed_count += 1;
        }
        self.timers.insert(
            id,
            TimerEntry {
                kind,
                delay,
                due,
                refed,
            },
        );
        if kind == TimerKind::Immediate {
            self.immediates.push_back(id);
        }
        id
    }

    pub(crate) fn clear(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.remove(&id) else {
            return false;
        };
        if let Some(due) = entry.due {
            self.due_order.remove(&(due, id));
        }
        if entry.refed {
            self.refed_count -= 1;
        }
        true
    }

    fn set_refed(&mut self, id: u32, refed: bool) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        if entry.refed != refed {
            entry.refed = refed;
            if refed {
                self.refed_count += 1;
            } else {
                self.refed_count -= 1;
            }
        }
        true
    }

    fn has_ref(&self, id: u32) -> bool {
        self.timers.get(&id).is_some_and(|entry| entry.refed)
    }

    fn refresh(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        if entry.kind == TimerKind::Immediate {
            return false;
        }
        let previous = entry.due.replace(Instant::now() + entry.delay);
        if let Some(previous) = previous {
            self.due_order.remove(&(previous, id));
        }
        let due = entry.due.expect("refreshed timer has a deadline");
        self.due_order.insert((due, id));
        true
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.due_order.first().map(|(due, _)| *due)
    }

    pub(crate) const fn has_refed(&self) -> bool {
        self.refed_count != 0
    }

    pub(crate) const fn next_id(&self) -> u32 {
        self.next_id
    }

    pub(crate) fn has_immediates(&self) -> bool {
        !self.immediates.is_empty()
    }

    pub(crate) fn take_due_timer(&mut self, now: Instant) -> Option<(u32, bool)> {
        let &(due, _) = self.due_order.first()?;
        if due > now {
            return None;
        }
        let (_, id) = self.due_order.pop_first()?;
        let Entry::Occupied(mut occupied) = self.timers.entry(id) else {
            return None;
        };
        if occupied.get().kind == TimerKind::Interval {
            let entry = occupied.get_mut();
            let next_due = Instant::now().max(now) + entry.delay;
            entry.due = Some(next_due);
            self.due_order.insert((next_due, id));
            Some((id, true))
        } else {
            let entry = occupied.remove();
            if entry.refed {
                self.refed_count -= 1;
            }
            Some((id, false))
        }
    }

    pub(crate) fn take_immediate_before(&mut self, cutoff_id: u32) -> Option<u32> {
        while let Some(&id) = self.immediates.front() {
            if id >= cutoff_id {
                return None;
            }
            self.immediates.pop_front();
            let Some(entry) = self.timers.remove(&id) else {
                continue;
            };
            if entry.kind == TimerKind::Immediate {
                if entry.refed {
                    self.refed_count -= 1;
                }
                return Some(id);
            }
            self.timers.insert(id, entry);
        }
        None
    }
}

fn timer_control<'js>(
    ctx: &Ctx<'js>,
    timers: &Rc<RefCell<TimerStore>>,
    control: impl Fn(&mut TimerStore, u32) -> bool + 'static,
) -> rquickjs::Result<Function<'js>> {
    let timers = Rc::clone(timers);
    Function::new(ctx.clone(), move |id: f64| -> bool {
        js_u32_from_f64(id).is_some_and(|id| control(&mut timers.borrow_mut(), id))
    })
}

pub(crate) fn install_timer_bridge<'js>(
    ctx: &Ctx<'js>,
    timers: &Rc<RefCell<TimerStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let schedule_timers = Rc::clone(timers);
    let schedule = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, kind: u32, delay_ms: u32, refed: bool| -> rquickjs::Result<u32> {
            let kind = match kind {
                0 => TimerKind::Timeout,
                1 => TimerKind::Interval,
                2 => TimerKind::Immediate,
                _ => return Err(Exception::throw_type(&call_ctx, "invalid timer kind")),
            };
            Ok(schedule_timers.borrow_mut().schedule(kind, delay_ms, refed))
        },
    )?;

    let set_ref_timers = Rc::clone(timers);
    let set_ref = Function::new(ctx.clone(), move |id: f64, refed: bool| -> bool {
        js_u32_from_f64(id).is_some_and(|id| set_ref_timers.borrow_mut().set_refed(id, refed))
    })?;

    helpers.set("scheduleTimer", schedule)?;
    helpers.set("clearTimer", timer_control(ctx, timers, TimerStore::clear)?)?;
    helpers.set("setTimerRef", set_ref)?;
    helpers.set(
        "timerHasRef",
        timer_control(ctx, timers, |store, id| store.has_ref(id))?,
    )?;
    helpers.set(
        "refreshTimer",
        timer_control(ctx, timers, TimerStore::refresh),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a non-negative integral f64 within u32 range before the cast"
)]
pub(crate) fn js_u32_from_f64(value: f64) -> Option<u32> {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > f64::from(u32::MAX) {
        return None;
    }
    Some(value as u32)
}

fn invoke_timer_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    formatted_slot: &RefCell<Option<String>>,
    id: u32,
    repeating: bool,
) -> Result<bool, RQuickJsError> {
    let func = bridge.borrow().invoke_timer_raw();
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut args = [
        qjs::JS_NewFloat64(f64::from(id)),
        if repeating {
            qjs::JS_TRUE
        } else {
            qjs::JS_FALSE
        },
    ];
    // SAFETY: `func` is kept alive by `BridgeHelpers` for the runtime's
    // lifetime (and `bridge` is no longer borrowed); both entries in `args` are
    // non-refcounted numeric/boolean primitives.
    let res = unsafe { qjs::JS_Call(ctx_ptr, func, qjs::JS_UNDEFINED, 2, args.as_mut_ptr()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(res) } {
        return Err(map_engine_error_recording(
            ctx,
            rquickjs::Error::Exception,
            formatted_slot,
        ));
    }
    // SAFETY: `ctx_ptr` is live and `res` is an owned non-exception JSValue.
    let ok = unsafe { qjs::JS_ToBool(ctx_ptr, res) };
    // SAFETY: `res` is owned by this function and released once here.
    unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
    if ok < 0 {
        return Err(map_engine_error_recording(
            ctx,
            rquickjs::Error::Exception,
            formatted_slot,
        ));
    }
    Ok(ok != 0)
}

pub(crate) fn fire_timer(
    runtime: &RQuickJsRuntime,
    id: u32,
    repeating: bool,
) -> Result<bool, RQuickJsError> {
    *runtime.last_formatted_exception.borrow_mut() = None;
    match runtime.context.with(|ctx| {
        invoke_timer_in_ctx(
            &ctx,
            &runtime.bridge,
            &runtime.last_formatted_exception,
            id,
            repeating,
        )
    }) {
        Ok(true) => Ok(true),
        other => {
            runtime.timers.borrow_mut().clear(id);
            other
        }
    }
}
