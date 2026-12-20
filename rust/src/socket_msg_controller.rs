//! JSON-lines messaging over a file descriptor, mirroring
//! `ulauncher/utils/socket_msg_controller.py`.
//!
//! The controller never owns the fd: the socket (or the extension runtime) closes
//! it. `close()` only closes the Gio stream wrappers, which is why they are
//! created with `close_fd=false`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gio::prelude::*;

use crate::json::{self, Json};

/// The two Gio Unix stream constructors are not wrapped by the `gio` crate, but
/// they live in the same library it already links, so declaring them here avoids
/// pulling in `gio-unix` bindings.
mod gio_unix {
    use std::os::raw::c_int;

    unsafe extern "C" {
        pub fn g_unix_input_stream_new(
            fd: c_int,
            close_fd: glib::ffi::gboolean,
        ) -> *mut gio::ffi::GInputStream;
        pub fn g_unix_output_stream_new(
            fd: c_int,
            close_fd: glib::ffi::gboolean,
        ) -> *mut gio::ffi::GOutputStream;
    }
}

fn unix_input_stream(fd: i32) -> gio::InputStream {
    unsafe { glib::translate::from_glib_full(gio_unix::g_unix_input_stream_new(fd, 0)) }
}

fn unix_output_stream(fd: i32) -> gio::OutputStream {
    unsafe { glib::translate::from_glib_full(gio_unix::g_unix_output_stream_new(fd, 0)) }
}

/// One IPC message, already parsed from its JSON line.
#[derive(Debug, Clone, PartialEq)]
pub struct Message(pub Json);

impl Message {
    pub fn as_json(&self) -> &Json {
        &self.0
    }

    pub fn into_json(self) -> Json {
        self.0
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.0.get(key)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Json::as_str)
    }
}

type CloseCallback = Rc<RefCell<Option<Box<dyn Fn()>>>>;

/// Read/write JSON messages over a socket pair.
#[derive(Clone)]
pub struct SocketMsgController {
    file_descriptor: i32,
    input: gio::DataInputStream,
    output: gio::OutputStream,
    on_close: CloseCallback,
    closed: Rc<Cell<bool>>,
}

impl std::fmt::Debug for SocketMsgController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketMsgController")
            .field("file_descriptor", &self.file_descriptor)
            .field("closed", &self.closed.get())
            .finish()
    }
}

impl SocketMsgController {
    pub fn new(file_descriptor: i32, on_close: Option<Box<dyn Fn()>>) -> Self {
        let input = gio::DataInputStream::new(&unix_input_stream(file_descriptor));
        let output = unix_output_stream(file_descriptor);
        Self {
            file_descriptor,
            input,
            output,
            on_close: Rc::new(RefCell::new(on_close)),
            closed: Rc::new(Cell::new(false)),
        }
    }

    pub fn file_descriptor(&self) -> i32 {
        self.file_descriptor
    }

    pub fn set_on_close(&self, callback: Box<dyn Fn()>) {
        *self.on_close.borrow_mut() = Some(callback);
    }

    fn trigger_close(&self) {
        if self.closed.replace(true) {
            return;
        }
        let callback = self.on_close.borrow_mut().take();
        if let Some(callback) = callback {
            callback();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.get()
    }

    /// Close the stream wrappers and run `on_close` once.
    pub fn close(&self) {
        let _ = self.input.close(gio::Cancellable::NONE);
        let _ = self.output.close(gio::Cancellable::NONE);
        self.trigger_close();
    }

    /// Serialize `data` and send it as one compact JSON line.
    pub fn send(&self, data: &Json) {
        let serialized = json::dumps_compact(data);
        if let Err(error) = self
            .output
            .write_all(serialized.as_bytes(), gio::Cancellable::NONE)
        {
            log::warn!("Failed to send message, connection likely closed: {error}");
            self.trigger_close();
            return;
        }
        if let Err(error) = self.output.write_all(b"\n", gio::Cancellable::NONE) {
            log::warn!("Failed to send message, connection likely closed: {error}");
            self.trigger_close();
            return;
        }
        if let Err(error) = self.output.flush(gio::Cancellable::NONE) {
            log::warn!("Failed to send message, connection likely closed: {error}");
            self.trigger_close();
        }
    }

    /// Send a Python object built from a JSON value, accepting anything that can
    /// be converted.
    pub fn send_value(&self, data: impl Into<Json>) {
        self.send(&data.into());
    }

    /// Read lines forever, calling `on_message` for each parsed message.
    ///
    /// Invalid JSON is logged and skipped. A raising handler does not stop the
    /// reader, and a closed connection runs `on_close` exactly once.
    pub fn listen<F: Fn(Json) + 'static>(&self, on_message: F) {
        let on_message: Rc<dyn Fn(Json)> = Rc::new(on_message);
        self.listen_inner(on_message);
    }

    fn listen_inner(&self, on_message: Rc<dyn Fn(Json)>) {
        let input = self.input.clone();
        let controller = self.clone();
        input.read_line_utf8_async(
            glib::Priority::DEFAULT,
            gio::Cancellable::NONE,
            move |result| {
                match result {
                    // I/O error - connection is broken.
                    Err(_) => {
                        controller.trigger_close();
                    }
                    // Connection closed normally.
                    Ok(None) => {
                        controller.trigger_close();
                    }
                    Ok(Some(line)) => {
                        let line = line.to_string();
                        match json::parse_py(&line) {
                            Ok(value) => {
                                let on_message = Rc::clone(&on_message);
                                let outcome =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        on_message(value)
                                    }));
                                if outcome.is_err() {
                                    log::error!("Error handling message: {line}");
                                }
                            }
                            Err(_) => log::warn!("Invalid JSON received: {line}"),
                        }
                        // Continue reading the next message.
                        controller.listen_inner(on_message);
                    }
                }
            },
        );
    }

    /// Read exactly one message, delivering `None` on EOF or error.
    ///
    /// Used by the synchronous call sites (the CLI bridge) that cannot pump the
    /// main loop while waiting for a reply.
    pub fn read_line_blocking(&self) -> Option<Json> {
        let line = self
            .input
            .read_line_utf8(gio::Cancellable::NONE)
            .ok()
            .flatten()?;
        json::parse_py(&line).ok()
    }
}

/// Compact representation of IPC message args for logging, mirroring
/// `summarize_ipc_args`.
pub fn summarize_ipc_args(args: &[Json]) -> String {
    const MAX_SCALAR_REPR: usize = 120;
    let mut parts = Vec::with_capacity(args.len());
    for arg in args {
        if let Some(object) = arg.as_object() {
            let mut fields = Vec::new();
            for key in ["type", "name", "ext_id"] {
                if let Some(value) = object.get(key) {
                    fields.push(format!("{key}={}", crate::data::py_repr(value)));
                }
            }
            for (key, value) in object {
                if let Some(items) = value.as_array() {
                    fields.push(format!("{key}=[{} items]", items.len()));
                }
            }
            parts.push(format!("{{{}}}", fields.join(", ")));
        } else {
            let rendered = crate::data::py_repr(arg);
            if rendered.chars().count() <= MAX_SCALAR_REPR {
                parts.push(rendered);
            } else {
                let truncated: String = rendered.chars().take(MAX_SCALAR_REPR - 3).collect();
                parts.push(format!("{truncated}..."));
            }
        }
    }
    format!("({})", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::io::AsRawFd;
    use std::rc::Rc;

    fn socket_pair() -> (
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    ) {
        std::os::unix::net::UnixStream::pair().unwrap()
    }

    /// Push a private main context as the thread default for the duration of `body`.
    ///
    /// The async stream APIs only run on the owner of the thread-default context, and
    /// the global default context can only be owned by one test thread at a time. A
    /// private context keeps parallel tests independent.
    fn with_context<R>(body: impl FnOnce(&glib::MainContext) -> R) -> R {
        use glib::translate::ToGlibPtr;

        let context = glib::MainContext::new();
        unsafe { glib::ffi::g_main_context_push_thread_default(context.to_glib_none().0) };
        let result = body(&context);
        unsafe { glib::ffi::g_main_context_pop_thread_default(context.to_glib_none().0) };
        result
    }

    /// Iterate `context` until `done` returns true (or the timeout).
    fn pump_until(context: &glib::MainContext, done: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !done() && start.elapsed() < std::time::Duration::from_secs(5) {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn read_available(peer: &mut std::os::unix::net::UnixStream) -> String {
        use std::io::Read;
        peer.set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .unwrap();
        let mut buffer = [0_u8; 4096];
        let read = peer.read(&mut buffer).unwrap();
        String::from_utf8_lossy(&buffer[..read]).into_owned()
    }

    #[test]
    fn sends_compact_json_with_newline() {
        let (parent, mut peer) = socket_pair();
        let controller = SocketMsgController::new(parent.as_raw_fd(), None);
        controller.send_value(json::parse_py(r#"{"hello": "world", "number": 123}"#).unwrap());
        assert_eq!(
            read_available(&mut peer),
            "{\"hello\": \"world\", \"number\": 123}\n"
        );
    }

    #[test]
    fn receives_messages() {
        use std::io::Write;
        with_context(|context| {
            let (parent, mut peer) = socket_pair();
            let controller = SocketMsgController::new(parent.as_raw_fd(), None);
            let received = Rc::new(RefCell::new(Vec::new()));
            let received_clone = Rc::clone(&received);
            controller.listen(move |message| received_clone.borrow_mut().push(message));

            peer.write_all(b"{\"type\": \"test\", \"value\": 42}\n")
                .unwrap();
            pump_until(context, || !received.borrow().is_empty());
            let received = received.borrow();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].get("value"), Some(&Json::Int(42)));
        });
    }

    #[test]
    fn peer_close_triggers_on_close_once() {
        with_context(|context| {
            let (parent, peer) = socket_pair();
            let calls = Rc::new(Cell::new(0));
            let calls_clone = Rc::clone(&calls);
            let controller = SocketMsgController::new(
                parent.as_raw_fd(),
                Some(Box::new(move || calls_clone.set(calls_clone.get() + 1))),
            );
            controller.listen(|_| {});
            drop(peer);
            pump_until(context, || calls.get() > 0);
            assert_eq!(calls.get(), 1);
            // Closing afterwards must not fire it again.
            controller.close();
            assert_eq!(calls.get(), 1);
        });
    }

    #[test]
    fn close_is_idempotent() {
        let (parent, _peer) = socket_pair();
        let calls = Rc::new(Cell::new(0));
        let calls_clone = Rc::clone(&calls);
        let controller = SocketMsgController::new(
            parent.as_raw_fd(),
            Some(Box::new(move || calls_clone.set(calls_clone.get() + 1))),
        );
        controller.close();
        controller.close();
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn send_after_peer_close_triggers_on_close() {
        let (parent, peer) = socket_pair();
        // Shut the peer down so the next write fails with a broken pipe instead of
        // silently landing in the socket buffer.
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        let closed = Rc::new(Cell::new(false));
        let closed_clone = Rc::clone(&closed);
        let controller = SocketMsgController::new(
            parent.as_raw_fd(),
            Some(Box::new(move || closed_clone.set(true))),
        );
        controller.send_value(Json::Object(Default::default()));
        assert!(closed.get());
    }

    #[test]
    fn handler_exception_does_not_stop_listening() {
        use std::io::Write;
        with_context(|context| {
            let (parent, mut peer) = socket_pair();
            let controller = SocketMsgController::new(parent.as_raw_fd(), None);
            let received = Rc::new(RefCell::new(Vec::new()));
            let received_clone = Rc::clone(&received);
            controller.listen(move |message| {
                received_clone.borrow_mut().push(message.clone());
                if message.get("fail").is_some() {
                    panic!("boom");
                }
            });
            peer.write_all(b"{\"fail\": true}\n").unwrap();
            pump_until(context, || !received.borrow().is_empty());
            peer.write_all(b"{\"ok\": true}\n").unwrap();
            pump_until(context, || received.borrow().len() >= 2);
            assert_eq!(received.borrow().len(), 2);
        });
    }

    #[test]
    fn summarize_matches_python_shape() {
        let args = vec![
            json::parse_py(r#"{"type": "t", "name": "n", "items": [1, 2]}"#).unwrap(),
            Json::Str("plain".to_string()),
        ];
        let summary = summarize_ipc_args(&args);
        assert!(summary.starts_with("({type='t', name='n', items=[2 items]}, 'plain')"));
    }
}
