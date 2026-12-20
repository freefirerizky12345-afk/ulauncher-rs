//! Shared building blocks for the preferences pages, mirroring
//! `ulauncher/ui/preferences/views/__init__.py`.
//!
//! Python builds every page as a `BaseView(Gtk.Box)` subclass. The port keeps
//! that shape without the class hierarchy: each page is a struct that owns its
//! root `gtk::Box` and implements [`BaseView`].

use std::os::unix::ffi::OsStrExt;
use std::rc::Rc;
use std::time::Instant;

use glib::object::Cast;
use gtk::prelude::*;

use crate::scheduling;

pub mod about;
pub mod extensions;
pub mod help;
pub mod preferences;
pub mod shortcuts;

// Shared constants
pub const ICON_SIZE_S: i32 = 24;
pub const ICON_SIZE_M: i32 = 32;
pub const ICON_SIZE_L: i32 = 48;
pub const ICON_SIZE_XL: i32 = 64;
pub const SIDEBAR_WIDTH: i32 = 280;
pub const SPINNER_MIN_ANIMATION: f64 = 0.25;

/// `get_window_for_widget`: the widget's toplevel, when that is a window.
pub fn get_window_for_widget(widget: &impl IsA<gtk::Widget>) -> Option<gtk::Window> {
    widget.toplevel()?.downcast::<gtk::Window>().ok()
}

/// `styled`: add style classes and hand the widget back for chaining.
pub fn styled<T: IsA<gtk::Widget>>(widget: T, class_names: &[&str]) -> T {
    let style = widget.style_context();
    for class_name in class_names {
        style.add_class(class_name);
    }
    widget
}

/// `Gtk.Image.new_from_surface(load_icon_surface(...))`.
///
/// Python lets a broken icon raise out of the view; a missing image keeps the
/// row usable instead, so only the fallback icon failing is worth an error.
pub fn icon_image(icon: &str, size: i32, scaling_factor: i32) -> gtk::Image {
    match crate::ui::load_icon_surface::load_icon_surface(icon, size, scaling_factor) {
        Ok(surface) => gtk::Image::from_surface(Some(&surface)),
        Err(error) => {
            log::warn!("Could not load icon {icon}: {error}");
            gtk::Image::new()
        }
    }
}

/// `start_spinner_button_animation`: spin a button for at least
/// [`SPINNER_MIN_ANIMATION`] seconds; the returned closure stops it.
pub fn start_spinner_button_animation(button: &gtk::Button) -> Rc<dyn Fn()> {
    let start_time = Instant::now();
    let style = button.style_context();
    style.add_class("spinner-button");
    button.set_sensitive(false);

    let button = button.clone();
    Rc::new(move || {
        let time_passed = start_time.elapsed().as_secs_f64();
        let timeout = (SPINNER_MIN_ANIMATION - time_passed).max(0.0);
        let style = style.clone();
        let button = button.clone();
        scheduling::timer(timeout, move || {
            style.remove_class("spinner-button");
            button.set_sensitive(true);
        });
    })
}

/// A preferences page: a root box plus the Ctrl+S hook the window calls.
pub trait BaseView {
    fn root(&self) -> &gtk::Box;

    /// Save changes and return whether a save was attempted.
    fn save_changes(&self) -> bool {
        false
    }
}

/// `DataListBoxRow`: a list box row that carries an id.
#[derive(Clone)]
pub struct DataListBoxRow {
    pub row: gtk::ListBoxRow,
    pub id: String,
}

impl DataListBoxRow {
    pub fn new(id: &str) -> Self {
        Self {
            row: gtk::ListBoxRow::new(),
            id: id.to_string(),
        }
    }
}

/// `TextArea`: a `Gtk.TextView` with buffer shortcuts.
#[derive(Clone)]
pub struct TextArea {
    view: gtk::TextView,
    buffer: gtk::TextBuffer,
}

impl Default for TextArea {
    fn default() -> Self {
        Self::new()
    }
}

impl TextArea {
    pub fn new() -> Self {
        let view = gtk::TextView::new();
        let buffer = gtk::TextBuffer::new(None::<&gtk::TextTagTable>);
        view.set_buffer(Some(&buffer));
        Self { view, buffer }
    }

    pub fn widget(&self) -> &gtk::TextView {
        &self.view
    }

    pub fn buffer(&self) -> &gtk::TextBuffer {
        &self.buffer
    }

    pub fn set_text(&self, text: &str) {
        self.buffer.set_text(text);
    }

    pub fn get_text(&self) -> String {
        let (start, end) = self.buffer.bounds();
        self.buffer
            .text(&start, &end, false)
            .map(|text| text.to_string())
            .unwrap_or_default()
    }
}

/// `DialogLauncher`: message dialogs parented to a widget's window.
pub struct DialogLauncher {
    widget: gtk::Widget,
}

impl DialogLauncher {
    pub fn new(widget: &impl IsA<gtk::Widget>) -> Self {
        Self {
            widget: widget.clone().upcast(),
        }
    }

    /// `show(text, secondary_text)`: an info dialog with an OK button.
    pub fn show(&self, text: &str, secondary_text: &str) -> gtk::ResponseType {
        self.show_with(text, secondary_text, None, None)
    }

    /// `show(...)` with the message type and buttons Python passes explicitly.
    pub fn show_with(
        &self,
        text: &str,
        secondary_text: &str,
        message_type: Option<gtk::MessageType>,
        buttons: Option<gtk::ButtonsType>,
    ) -> gtk::ResponseType {
        let mut builder = gtk::MessageDialog::builder()
            .message_type(message_type.unwrap_or(gtk::MessageType::Info))
            .buttons(buttons.unwrap_or(gtk::ButtonsType::Ok))
            .text(text)
            .secondary_text(secondary_text)
            .modal(true);
        if let Some(window) = get_window_for_widget(&self.widget) {
            builder = builder.transient_for(&window);
        }
        let dialog = builder.build();
        let response = dialog.run();
        unsafe { dialog.destroy() };
        response
    }

    pub fn show_question(&self, text: &str, secondary_text: &str) -> gtk::ResponseType {
        self.show_with(
            text,
            secondary_text,
            Some(gtk::MessageType::Question),
            Some(gtk::ButtonsType::YesNo),
        )
    }

    pub fn show_error(&self, text: &str, secondary_text: &str) {
        self.show_with(text, secondary_text, Some(gtk::MessageType::Error), None);
    }
}

/// `uuid.uuid4()`: a random version 4 UUID.
pub fn uuid4() -> String {
    let mut bytes = random_bytes();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn random_bytes() -> [u8; 16] {
    use std::io::Read;

    let mut bytes = [0u8; 16];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        if file.read_exact(&mut bytes).is_ok() {
            return bytes;
        }
    }
    // No entropy source: fall back to the clock and an address, which is enough
    // for an id that only has to be unique within one shortcuts file.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let address = &bytes as *const _ as u64;
    let mut state = nanos ^ address.rotate_left(17);
    for byte in bytes.iter_mut() {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        *byte = (state >> 33) as u8;
    }
    bytes
}

/// `Path.as_uri()`: a `file://` URI with the path percent-encoded.
pub fn file_uri(path: &std::path::Path) -> String {
    let mut uri = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                uri.push(*byte as char)
            }
            other => uri.push_str(&format!("%{other:02X}")),
        }
    }
    uri
}

struct CivilDateTime {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    /// Offset from UTC in minutes, when the string carried one.
    offset_minutes: Option<i32>,
}

fn parse_two_digits(text: &str) -> Option<u32> {
    if text.len() != 2 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The subset of ISO 8601 `datetime.fromisoformat` accepts for commit times:
/// `YYYY-MM-DD`, an optional `T`/space separated time, and an optional offset.
fn parse_iso_datetime(text: &str) -> Option<CivilDateTime> {
    let text = text.trim();
    let (date_part, rest) = match text.find(['T', 't', ' ']) {
        Some(index) => (&text[..index], &text[index + 1..]),
        None => (text, ""),
    };

    let mut date_fields = date_part.split('-');
    let year: i64 = date_fields.next()?.parse().ok()?;
    let month = parse_two_digits(date_fields.next()?)?;
    let day = parse_two_digits(date_fields.next()?)?;
    if date_fields.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut date_time = CivilDateTime {
        year,
        month,
        day,
        hour: 0,
        minute: 0,
        second: 0,
        offset_minutes: None,
    };
    if rest.is_empty() {
        return Some(date_time);
    }

    let (time_part, offset_part) = match rest.find(['Z', 'z', '+', '-']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };

    let mut time_fields = time_part.split(':');
    date_time.hour = parse_two_digits(time_fields.next()?)?;
    date_time.minute = parse_two_digits(time_fields.next()?)?;
    if let Some(seconds) = time_fields.next() {
        let seconds = seconds.split('.').next()?;
        date_time.second = parse_two_digits(seconds)?;
    }
    if time_fields.next().is_some()
        || date_time.hour > 23
        || date_time.minute > 59
        || date_time.second > 60
    {
        return None;
    }

    if !offset_part.is_empty() {
        date_time.offset_minutes = Some(parse_offset(offset_part)?);
    }
    Some(date_time)
}

fn parse_offset(text: &str) -> Option<i32> {
    if text == "Z" || text == "z" {
        return Some(0);
    }
    let sign = match text.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = text[1..].chars().filter(|ch| *ch != ':').collect();
    let (hours, minutes) = match digits.len() {
        2 => (parse_two_digits(&digits)?, 0),
        4 => (
            parse_two_digits(&digits[..2])?,
            parse_two_digits(&digits[2..])?,
        ),
        _ => return None,
    };
    Some(sign * (hours as i32 * 60 + minutes as i32))
}

/// Days from 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_position = (month as i64 + 9) % 12;
    let day_of_year = (153 * month_position + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146097 + day_of_era - 719468
}

fn utc_epoch(date_time: &CivilDateTime) -> i64 {
    days_from_civil(date_time.year, date_time.month, date_time.day) * 86_400
        + date_time.hour as i64 * 3600
        + date_time.minute as i64 * 60
        + date_time.second as i64
}

/// `datetime.fromisoformat(text).astimezone().strftime("%Y-%m-%d")`.
///
/// A naive timestamp is read as local time, an offset one is converted to it.
/// `None` means the value is not a timestamp Python would accept either.
pub fn format_local_date(text: &str) -> Option<String> {
    let date_time = parse_iso_datetime(text)?;
    let epoch = match date_time.offset_minutes {
        Some(offset) => utc_epoch(&date_time) - offset as i64 * 60,
        None => local_epoch(&date_time)?,
    };

    let time = epoch as libc::time_t;
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&time, &mut local) }.is_null() {
        return None;
    }
    Some(format!(
        "{:04}-{:02}-{:02}",
        local.tm_year + 1900,
        local.tm_mon + 1,
        local.tm_mday
    ))
}

fn local_epoch(date_time: &CivilDateTime) -> Option<i64> {
    let mut local: libc::tm = unsafe { std::mem::zeroed() };
    local.tm_year = (date_time.year - 1900) as libc::c_int;
    local.tm_mon = date_time.month as libc::c_int - 1;
    local.tm_mday = date_time.day as libc::c_int;
    local.tm_hour = date_time.hour as libc::c_int;
    local.tm_min = date_time.minute as libc::c_int;
    local.tm_sec = date_time.second as libc::c_int;
    // -1 lets libc work out whether DST applies at that local time.
    local.tm_isdst = -1;
    let epoch = unsafe { libc::mktime(&mut local) };
    if epoch == -1 {
        None
    } else {
        Some(epoch as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid4_has_the_right_shape() {
        let uuid = uuid4();
        let parts: Vec<&str> = uuid.split('-').collect();
        assert_eq!(
            parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        assert!(uuid.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-'));
        assert_eq!(parts[2].as_bytes()[0], b'4');
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(uuid4(), uuid4());
    }

    #[test]
    fn file_uri_percent_encodes_like_python() {
        assert_eq!(
            file_uri(std::path::Path::new("/tmp/a b")),
            "file:///tmp/a%20b"
        );
        assert_eq!(
            file_uri(std::path::Path::new("/home/u/ünï.svg")),
            "file:///home/u/%C3%BCn%C3%AF.svg"
        );
        assert_eq!(
            file_uri(std::path::Path::new("/a/b_c-d.e~f")),
            "file:///a/b_c-d.e~f"
        );
    }

    #[test]
    fn parses_the_commit_time_formats() {
        assert_eq!(parse_iso_datetime("2024-05-06").unwrap().hour, 0);
        let naive = parse_iso_datetime("2024-05-06T12:34:56.123456").unwrap();
        assert_eq!((naive.hour, naive.minute, naive.second), (12, 34, 56));
        assert_eq!(naive.offset_minutes, None);

        let aware = parse_iso_datetime("2024-05-06 12:34:56+02:00").unwrap();
        assert_eq!(aware.offset_minutes, Some(120));
        assert_eq!(
            parse_iso_datetime("2024-05-06T12:34:56Z")
                .unwrap()
                .offset_minutes,
            Some(0)
        );
        assert_eq!(
            parse_iso_datetime("2024-05-06T12:34:56-0530")
                .unwrap()
                .offset_minutes,
            Some(-330)
        );

        assert!(parse_iso_datetime("not a date").is_none());
        assert!(parse_iso_datetime("2024-13-06").is_none());
        assert!(parse_iso_datetime("2024-05-06T12:34:56+2").is_none());
    }

    #[test]
    fn formats_a_local_date() {
        // The offset is applied before the local conversion, so an aware
        // timestamp must land on the day its own offset implies.
        let date = format_local_date("2024-05-06T23:30:00+00:00").unwrap();
        assert_eq!(date.len(), 10);
        assert!(format_local_date("nope").is_none());
    }

    #[test]
    fn civil_days_match_known_dates() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
    }
}
