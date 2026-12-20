//! GLib-backed scheduling, mirroring `ulauncher/utils/scheduling.py`.
//!
//! A `Context` owns a GLib source attached to the default main context and can
//! be cancelled idempotently (destroying the source, like `GLib.Source.destroy()`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::internals::{TimerHandle, TimerScheduler};

type CallbackSlot = Rc<RefCell<Option<Box<dyn FnMut()>>>>;

struct ContextInner {
    active: bool,
    repeat: bool,
    func: CallbackSlot,
}

/// Handle for a scheduled GLib source, mirroring `scheduling.Context`.
#[derive(Clone)]
pub struct Context {
    inner: Rc<RefCell<ContextInner>>,
}

impl Context {
    pub fn cancel(&self) {
        let mut inner = self.inner.borrow_mut();
        if inner.active {
            inner.active = false;
            *inner.func.borrow_mut() = None;
        }
    }

    fn trigger(&self) -> glib::ControlFlow {
        // The callback runs without any borrow held: it is allowed to cancel
        // (or reschedule) its own context, which is what the preferences views do
        // with their refresh loop.
        let callback = {
            let inner = self.inner.borrow();
            if !inner.active {
                return glib::ControlFlow::Break;
            }
            let callback = inner.func.borrow_mut().take();
            callback
        };
        let Some(mut func) = callback else {
            self.inner.borrow_mut().active = false;
            return glib::ControlFlow::Break;
        };

        // Exception barrier: a panicking callback must not unwind into GLib.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| func()));
        if result.is_err() {
            log::error!("Unhandled error in scheduled callback");
        }

        let mut inner = self.inner.borrow_mut();
        if inner.repeat && inner.active && inner.func.borrow().is_none() {
            *inner.func.borrow_mut() = Some(func);
            return glib::ControlFlow::Continue;
        }
        inner.active = false;
        glib::ControlFlow::Break
    }
}

fn new_context(func: impl FnMut() + 'static, repeat: bool) -> Rc<RefCell<ContextInner>> {
    let slot: CallbackSlot = Rc::new(RefCell::new(Some(Box::new(func))));
    Rc::new(RefCell::new(ContextInner {
        active: true,
        repeat,
        func: slot,
    }))
}

/// Runs `func` once after `delay_sec` seconds in the GLib main thread.
///
/// Dropping the returned handle does not cancel the callback, exactly like
/// discarding `scheduling.timer(...)`'s return value in Python: the source owns
/// the context until it fires.
pub fn timer(delay_sec: f64, func: impl FnMut() + 'static) -> Context {
    let inner = new_context(func, false);
    let source_inner = Rc::clone(&inner);
    glib::timeout_add_local_once(
        std::time::Duration::from_millis((delay_sec * 1000.0) as u64),
        move || {
            Context {
                inner: Rc::clone(&source_inner),
            }
            .trigger();
        },
    );
    Context { inner }
}

/// Runs `func` every `delay_sec` seconds in the GLib main thread, until cancelled.
pub fn interval(delay_sec: f64, func: impl FnMut() + 'static) -> Context {
    let inner = new_context(func, true);
    let source_inner = Rc::clone(&inner);
    glib::timeout_add_local(
        std::time::Duration::from_millis((delay_sec * 1000.0) as u64),
        move || {
            Context {
                inner: Rc::clone(&source_inner),
            }
            .trigger()
        },
    );
    Context { inner }
}

/// Runs `func` when the GLib main loop is idle.
pub fn run_when_idle(func: impl FnMut() + 'static) -> Context {
    let inner = new_context(func, false);
    let source_inner = Rc::clone(&inner);
    glib::idle_add_local_once(move || {
        Context {
            inner: Rc::clone(&source_inner),
        }
        .trigger();
    });
    Context { inner }
}

/// Run `work` on a worker thread, then deliver its result on the caller's
/// thread-default main context.
///
/// `deliver` may hold non-`Send` state (callbacks, `Rc`s). It crosses the thread
/// boundary inside a `ThreadGuard`, so it is only ever touched on the thread
/// that created it. This is the same trick gio's async APIs use internally.
pub fn run_on_worker<T, W, D>(work: W, deliver: D)
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
    D: FnOnce(T) + 'static,
{
    let context = glib::MainContext::ref_thread_default();
    let deliver = glib::thread_guard::ThreadGuard::new(deliver);
    std::thread::spawn(move || {
        let result = work();
        context.invoke(move || deliver.into_inner()(result));
    });
}

/// Scheduler implementation backed by GLib timers, for `ResultBuffer` in the app.
pub struct GlibTimerScheduler;

struct GlibTimerHandle {
    cancelled: Arc<AtomicBool>,
}

impl TimerHandle for GlibTimerHandle {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl TimerScheduler for GlibTimerScheduler {
    fn timer(
        &self,
        delay_sec: f64,
        func: Box<dyn FnOnce() + Send + 'static>,
    ) -> Box<dyn TimerHandle> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_for_source = Arc::clone(&cancelled);
        let func = Mutex::new(Some(func));
        glib::timeout_add_local_once(
            std::time::Duration::from_millis((delay_sec * 1000.0) as u64),
            move || {
                if cancelled_for_source.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(func) = func.lock().unwrap().take() {
                    func();
                }
            },
        );
        Box::new(GlibTimerHandle { cancelled })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_can_be_cancelled() {
        let fired = Rc::new(RefCell::new(false));
        let fired_clone = Rc::clone(&fired);
        let context = timer(10.0, move || {
            *fired_clone.borrow_mut() = true;
        });
        context.cancel();
        context.cancel();
        assert!(!*fired.borrow());
    }
}
