//! Extension status and error-message formatting for the preferences view,
//! mirroring `ulauncher/ui/preferences/utils/ext_utils.py`.
//!
//! Everything here is pure: the view reads the record's flags and the service's
//! running state, so these functions stay testable without a GTK loop.

use indexmap::IndexMap;

use crate::data::{py_str, py_truthy};
use crate::extension_manifest::ExtError;
use crate::extension_record::ErrorData;
use crate::json::Json;

/// `ExtStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtStatus {
    On,
    Off,
    Error,
    Stopped,
    Preview,
}

impl ExtStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ExtStatus::On => "on",
            ExtStatus::Off => "off",
            ExtStatus::Error => "error",
            ExtStatus::Stopped => "stopped",
            ExtStatus::Preview => "preview",
        }
    }
}

/// `get_status_str`; the order decides what the badge shows when several apply.
pub fn get_status_str(
    has_error: bool,
    is_enabled: bool,
    is_running: bool,
    is_preview: bool,
) -> ExtStatus {
    if has_error {
        return ExtStatus::Error;
    }
    if !is_enabled {
        return ExtStatus::Off;
    }
    if !is_running {
        return ExtStatus::Stopped;
    }
    if is_preview {
        return ExtStatus::Preview;
    }
    ExtStatus::On
}

/// `html.escape` with `quote=True`: everything Python's default escapes,
/// including the `&#x27;` form for a single quote.
pub fn html_escape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&#x27;"),
            _ => output.push(ch),
        }
    }
    output
}

/// The named entities `html.unescape` handles that show up in extension
/// instructions. The numeric forms are handled separately.
const NAMED_ENTITIES: &[(&str, &str)] = &[
    ("amp", "&"),
    ("lt", "<"),
    ("gt", ">"),
    ("quot", "\""),
    ("apos", "'"),
    ("nbsp", "\u{a0}"),
    ("iexcl", "¡"),
    ("cent", "¢"),
    ("pound", "£"),
    ("curren", "¤"),
    ("yen", "¥"),
    ("brvbar", "¦"),
    ("sect", "§"),
    ("uml", "¨"),
    ("copy", "©"),
    ("ordf", "ª"),
    ("laquo", "«"),
    ("not", "¬"),
    ("shy", "\u{ad}"),
    ("reg", "®"),
    ("macr", "¯"),
    ("deg", "°"),
    ("plusmn", "±"),
    ("sup2", "²"),
    ("sup3", "³"),
    ("acute", "´"),
    ("micro", "µ"),
    ("para", "¶"),
    ("middot", "·"),
    ("cedil", "¸"),
    ("sup1", "¹"),
    ("ordm", "º"),
    ("raquo", "»"),
    ("frac14", "¼"),
    ("frac12", "½"),
    ("frac34", "¾"),
    ("iquest", "¿"),
    ("times", "×"),
    ("divide", "÷"),
    ("ndash", "–"),
    ("mdash", "—"),
    ("lsquo", "‘"),
    ("rsquo", "’"),
    ("sbquo", "‚"),
    ("ldquo", "“"),
    ("rdquo", "”"),
    ("bdquo", "„"),
    ("dagger", "†"),
    ("Dagger", "‡"),
    ("bull", "•"),
    ("hellip", "…"),
    ("permil", "‰"),
    ("prime", "′"),
    ("Prime", "″"),
    ("lsaquo", "‹"),
    ("rsaquo", "›"),
    ("oline", "‾"),
    ("frasl", "⁄"),
    ("euro", "€"),
    ("trade", "™"),
    ("larr", "←"),
    ("uarr", "↑"),
    ("rarr", "→"),
    ("darr", "↓"),
    ("harr", "↔"),
    ("ne", "≠"),
    ("le", "≤"),
    ("ge", "≥"),
    ("spades", "♠"),
    ("clubs", "♣"),
    ("hearts", "♥"),
    ("diams", "♦"),
];

/// `html.unescape`: named entities plus `&#nnn;` and `&#xhh;`.
pub fn html_unescape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find(';') else {
            // No terminator left: the rest cannot contain another entity.
            output.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..end];
        let replacement = if let Some(number) = entity.strip_prefix('#') {
            let code = if let Some(hex) = number
                .strip_prefix('x')
                .or_else(|| number.strip_prefix('X'))
            {
                u32::from_str_radix(hex, 16).ok()
            } else {
                number.parse::<u32>().ok()
            };
            code.and_then(char::from_u32).map(|ch| ch.to_string())
        } else {
            NAMED_ENTITIES
                .iter()
                .find(|(name, _)| *name == entity)
                .map(|(_, value)| (*value).to_string())
        };
        match replacement {
            Some(value) => {
                output.push_str(&value);
                rest = &after[end + 1..];
            }
            // Unknown entity: keep the ampersand and keep scanning after it, so
            // a later valid entity still gets replaced.
            None => {
                output.push('&');
                rest = after;
            }
        }
    }
    output.push_str(rest);
    output
}

/// Format text as an inline code block with Pango markup (monospace font with background).
pub fn fmt_pango_code_block(text: &str) -> String {
    format!(
        "<span face=\"monospace\" bgcolor=\"#90600050\">{}</span>",
        html_escape(text)
    )
}

fn starts_with_ignore_case(text: &str, needle: &str) -> bool {
    text.get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
}

/// Convert HTML `<code>` tags to Pango-formatted inline code blocks.
///
/// Mirrors `<code(?:\s+[^>]*)?>(.*?)</code>` with `IGNORECASE | DOTALL`: the
/// opening tag is `<code`, optionally followed by whitespace and attributes,
/// and the content runs to the next matching closing tag (non-greedy).
pub fn autofmt_pango_code_block(text: &str) -> String {
    if !text.to_ascii_lowercase().contains("<code") {
        return text.to_string();
    }

    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let candidate = &rest[start..];
        if !starts_with_ignore_case(candidate, "<code") {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        }
        // The tag name must end here or be followed by whitespace, so `<codex>`
        // is not an opening tag.
        let after_name = &candidate["<code".len()..];
        if !after_name.starts_with(|ch: char| ch == '>' || ch.is_whitespace()) {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        }
        let Some(open_end) = after_name.find('>') else {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        };
        let content_start = "<code".len() + open_end + 1;
        let content = &candidate[content_start..];
        let Some(close_pos) = find_closing_tag(content) else {
            output.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        };
        output.push_str(&rest[..start]);
        output.push_str(&fmt_pango_code_block(&html_unescape(&content[..close_pos])));
        rest = &content[close_pos + "</code>".len()..];
    }
    output.push_str(rest);
    output
}

/// Position of the next case-insensitive `</code>` in `text`.
fn find_closing_tag(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index + "</code>".len() <= bytes.len() {
        if text
            .get(index..index + "</code>".len())
            .is_some_and(|slice| {
                slice.eq_ignore_ascii_case("</code>") && text.is_char_boundary(index)
            })
        {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn anchor(text: &str, url: &str) -> String {
    let escaped = html_escape(url);
    format!("{text}: <a href=\"{escaped}\">{escaped}</a>")
}

fn report_link(website_url: &str, issues_url: &str) -> String {
    if !issues_url.is_empty() {
        return anchor("report the issue", issues_url);
    }
    if !website_url.is_empty() {
        return anchor(
            "report this to the author via their repository",
            website_url,
        );
    }
    String::new()
}

/// Append a link hint paragraph when a repository is known.
fn with_report_link(message: &mut String, website_url: &str, issues_url: &str) {
    let link = report_link(website_url, issues_url);
    if !link.is_empty() {
        message.push_str(&format!("\n\n<small>You can {link}</small>"));
    }
}

/// `get_error_message`: the explanation shown for a failed extension.
pub fn get_error_message(error: &ErrorData, website_url: &str, issues_url: &str) -> String {
    let error_type = error.get_str_or("type", "");
    let error_message = match error.get("message") {
        Some(Json::Null) | None => String::new(),
        Some(value) => py_str(value),
    };

    let static_message = match error_type.as_str() {
        "Invalid" => Some(
            "The extension has an invalid manifest. Please report this issue to the extension \
             developer, and attach the logs for details.",
        ),
        "Incompatible" => Some("The extension is not compatible with this version of Ulauncher."),
        "FailedToStart" => Some(concat!(
            "Ulauncher could not start the extension process. This is usually a problem with the ",
            "system rather than the extension itself.\n\n<small>Details: "
        )),
        _ => None,
    };

    if let Some(static_message) = static_message {
        if error_type == "FailedToStart" {
            return format!("{static_message}{}</small>", html_escape(&error_message));
        }
        return static_message.to_string();
    }

    match error_type.as_str() {
        "Exited" => {
            let mut message = "The extension exited with an error.".to_string();
            if !error_message.is_empty() {
                message.push_str(&format!(
                    "\n\n<small>Details: {}</small>",
                    html_escape(&error_message)
                ));
            }
            with_report_link(&mut message, website_url, issues_url);
            message
        }
        "Terminated" => {
            let mut message =
                "The extension crashed. Ensure that you read and followed the instructions on the \
                 extension repository page, and check the error log and report the error otherwise."
                    .to_string();
            with_report_link(&mut message, website_url, issues_url);
            message
        }
        "MissingInternals" => "The extension is trying to import internal Ulauncher application \
             methods which are not part of the extension API. This is not supported and it can \
             break the extension any time Ulauncher changes, moves or removes internal code. \
             Please report this issue to the extension developer."
            .to_string(),
        "MissingModule" => {
            let module_name = error_message;
            let mut message = format!(
                "The extension crashed because it could not import module <b>{}</b>.\n\n\
                 Try installing this module manually:\n{}\n\nThen restart Ulauncher.",
                html_escape(&module_name),
                fmt_pango_code_block(&format!("pip3 install {module_name} --user"))
            );
            let link = report_link(website_url, issues_url);
            if !link.is_empty() {
                message.push_str(&format!("\n\n<small>If that doesn't help, {link}</small>"));
            }
            message
        }
        _ => {
            let mut message = if error_message.is_empty() {
                format!("Unknown error type: {error_type}")
            } else {
                html_escape(&error_message)
            };
            with_report_link(&mut message, website_url, issues_url);
            message
        }
    }
}

/// `install_errors`/`ext_exceptions` failures reach the handlers as text; this
/// keeps the category so the dialogs can pick the right wording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OperationError {
    Url(String),
    Network(String),
    Manifest(String),
    Compatibility(String),
    Dependency(String),
    Extension(String),
    Other(String),
}

impl OperationError {
    pub fn message(&self) -> &str {
        match self {
            OperationError::Url(message)
            | OperationError::Network(message)
            | OperationError::Manifest(message)
            | OperationError::Compatibility(message)
            | OperationError::Dependency(message)
            | OperationError::Extension(message)
            | OperationError::Other(message) => message,
        }
    }

    /// The error name Python reports for an unexpected failure.
    pub fn type_name(&self) -> &'static str {
        match self {
            OperationError::Url(_) => "UrlError",
            OperationError::Network(_) => "NetworkError",
            OperationError::Manifest(_) => "ManifestError",
            OperationError::Compatibility(_) => "CompatibilityError",
            OperationError::Dependency(_) => "DependencyError",
            OperationError::Extension(_) => "ExtensionError",
            OperationError::Other(_) => "Exception",
        }
    }
}

impl From<crate::install_errors::InstallError> for OperationError {
    fn from(error: crate::install_errors::InstallError) -> Self {
        use crate::install_errors::InstallError;
        match error {
            InstallError::Url(message) => OperationError::Url(message),
            InstallError::Network(message) => OperationError::Network(message),
            InstallError::Install(message) => OperationError::Extension(message),
        }
    }
}

impl From<ExtError> for OperationError {
    fn from(error: ExtError) -> Self {
        match error {
            ExtError::Manifest(message) => OperationError::Manifest(message),
            ExtError::Compatibility(message) => OperationError::Compatibility(message),
            ExtError::Dependency(message) => OperationError::Dependency(message),
        }
    }
}

/// The primary and secondary text of the failure dialog.
pub fn operation_error_text(
    error: &OperationError,
    url: &str,
    operation: &str,
    user_extensions: &std::path::Path,
) -> (String, String) {
    let error_message = error.message();
    let updating = operation == "update";

    match error {
        OperationError::Url(_) => (
            "Invalid Extension URL".to_string(),
            "The URL should be a HTTPS git repository link or a path to a local git repository.\n\n\
             Examples:\n• https://github.com/user/repo.git\n• https://codeberg.org/user/repo.git"
                .to_string(),
        ),
        OperationError::Manifest(_) => (
            "Extension Manifest Error".to_string(),
            format!("There's an error in the extension manifest:\n\n{error_message}"),
        ),
        OperationError::Compatibility(_) => (
            "Version Incompatibility".to_string(),
            format!(
                "Version incompatibility error:\n{error_message}\n\n\
                 Please make sure that the URL you have entered is for a Ulauncher extension, \
                 and that you are running the latest version of Ulauncher."
            ),
        ),
        OperationError::Network(_) => {
            let advice = if updating {
                format!(
                    "A network error occurred while updating: {error_message}\n\n\
                     Please check that your network is ok, that the repository is still accessible, \
                     and that the extension repository has all the required files."
                )
            } else {
                format!(
                    "A network error occurred: {error_message}\n\n\
                     Please check that your network is ok, that the repository is not private, \
                     and that the extension has all the required files."
                )
            };
            (
                "Network Error".to_string(),
                format!(
                    "{advice}\n\nYou can also install extensions manually by adding them to \
                     {}.",
                    user_extensions.display()
                ),
            )
        }
        OperationError::Dependency(_) => (
            format!(
                "Dependency {} Failed",
                if updating { "Update" } else { "Installation" }
            ),
            format!(
                "Failed to {} extension dependencies:\n\n{error_message}\n\n\
                 If nothing seems clearly wrong on your end, consider contacting the extension \
                 author and let them know about this problem.",
                if updating { "update" } else { "install" }
            ),
        ),
        OperationError::Extension(_) => (format!("{} Failed", title_case(operation)), error_message.to_string()),
        OperationError::Other(_) => {
            let mut secondary = format!(
                "An unexpected error occurred.\n\n\
                 Please copy the technical details and report this problem via GitHub issues:\n\
                 https://github.com/Ulauncher/Ulauncher/issues\n\n\
                 Technical details:\n{}: {error_message}",
                error.type_name()
            );
            if url.starts_with("http") {
                secondary.push_str(&format!(
                    "\n\nYou can also let the extension author know about this problem at: {url}"
                ));
            }
            (format!("{} Failed", title_case(operation)), secondary)
        }
    }
}

/// Python's `str.title()` for the operation names used here.
fn title_case(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut start_of_word = true;
    for ch in text.chars() {
        if ch.is_alphabetic() {
            if start_of_word {
                output.extend(ch.to_uppercase());
            } else {
                output.extend(ch.to_lowercase());
            }
            start_of_word = false;
        } else {
            output.push(ch);
            start_of_word = true;
        }
    }
    output
}

/// Keep `IndexMap` in this module's public surface for the views' helper types.
pub type JsonMap = IndexMap<String, Json>;

/// Whether a record is shown as enabled; used by the sidebar badge.
pub fn pref_truthy(value: &Json) -> bool {
    py_truthy(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEBSITE: &str = "https://host.tld/u/r";
    const ISSUES: &str = "https://tracker.tld/u/r/-/issues";

    fn error(error_type: &str, message: Option<&str>) -> ErrorData {
        let mut data = ErrorData::new();
        data.set_str("type", error_type).unwrap();
        if let Some(message) = message {
            data.set_str("message", message).unwrap();
        }
        data
    }

    #[test]
    fn report_link_prefers_the_tracker_and_is_omitted_without_urls() {
        let cases = [
            (WEBSITE, ISSUES, Some(ISSUES)),
            (WEBSITE, "", Some(WEBSITE)),
            ("", "", None),
        ];
        for (website, issues, expected_url) in cases {
            let message = get_error_message(&error("Exited", Some("boom")), website, issues);
            let expected = match expected_url {
                None => "The extension exited with an error.\n\n<small>Details: boom</small>"
                    .to_string(),
                Some(url) => format!(
                    "The extension exited with an error.\n\n<small>Details: boom</small>\n\n\
                     <small>You can {}: <a href=\"{url}\">{url}</a></small>",
                    if url == ISSUES {
                        "report the issue"
                    } else {
                        "report this to the author via their repository"
                    }
                ),
            };
            assert_eq!(message, expected);
        }
    }

    #[test]
    fn missing_module_links_the_issue_tracker() {
        let message = get_error_message(&error("MissingModule", Some("requests")), WEBSITE, ISSUES);
        assert!(message.contains("pip3 install requests --user"));
        assert!(message.contains(&format!(
            "report the issue: <a href=\"{ISSUES}\">{ISSUES}</a>"
        )));
    }

    #[test]
    fn terminated_links_the_issue_tracker_and_not_the_website() {
        let message = get_error_message(&error("Terminated", None), WEBSITE, ISSUES);
        assert!(message.contains(&format!(
            "You can report the issue: <a href=\"{ISSUES}\">{ISSUES}</a>"
        )));
        assert!(!message.contains(WEBSITE));
    }

    #[test]
    fn error_text_is_escaped_into_the_markup() {
        let message = get_error_message(
            &error("Exited", Some("<b>boom</b> & <a href='x'>l</a>")),
            WEBSITE,
            ISSUES,
        );
        assert!(!message.contains("<b>boom</b>"));
        assert!(!message.contains("href='x'"));
        assert!(message.contains("&lt;b&gt;boom&lt;/b&gt;"));
    }

    #[test]
    fn url_is_escaped_into_the_markup() {
        let message = get_error_message(
            &error("Exited", Some("boom")),
            "",
            "https://host.tld/?a=\"><b>x</b>",
        );
        assert!(!message.contains("<b>x</b>"));
        assert!(message.contains("&quot;&gt;&lt;b&gt;"));
    }

    #[test]
    fn autofmt_returns_text_unchanged_when_no_code_tags() {
        assert_eq!(autofmt_pango_code_block("Hello world"), "Hello world");
    }

    #[test]
    fn autofmt_converts_code_tags_to_pango_markup() {
        assert_eq!(
            autofmt_pango_code_block("Run <code>pip install</code> to install"),
            "Run <span face=\"monospace\" bgcolor=\"#90600050\">pip install</span> to install"
        );
    }

    #[test]
    fn autofmt_converts_code_tags_with_attributes() {
        assert_eq!(
            autofmt_pango_code_block("Run <code class=\"highlight\">pip install</code> to install"),
            "Run <span face=\"monospace\" bgcolor=\"#90600050\">pip install</span> to install"
        );
    }

    #[test]
    fn autofmt_is_case_insensitive_and_multiline() {
        assert_eq!(
            autofmt_pango_code_block("<CODE>a\nb</CODE>"),
            "<span face=\"monospace\" bgcolor=\"#90600050\">a\nb</span>"
        );
    }

    #[test]
    fn autofmt_unescapes_the_code_content_before_escaping_it() {
        assert_eq!(
            autofmt_pango_code_block("<code>a &amp;&amp; b &lt; c</code>"),
            "<span face=\"monospace\" bgcolor=\"#90600050\">a &amp;&amp; b &lt; c</span>"
        );
    }

    #[test]
    fn autofmt_leaves_an_unclosed_tag_alone() {
        assert_eq!(autofmt_pango_code_block("Run <code>x"), "Run <code>x");
    }

    #[test]
    fn status_precedence_matches_python() {
        assert_eq!(get_status_str(true, true, true, true), ExtStatus::Error);
        assert_eq!(get_status_str(false, false, true, true), ExtStatus::Off);
        assert_eq!(get_status_str(false, true, false, true), ExtStatus::Stopped);
        assert_eq!(get_status_str(false, true, true, true), ExtStatus::Preview);
        assert_eq!(get_status_str(false, true, true, false), ExtStatus::On);
    }

    #[test]
    fn html_escape_uses_python_forms() {
        assert_eq!(
            html_escape("a&b<c>d\"e'f"),
            "a&amp;b&lt;c&gt;d&quot;e&#x27;f"
        );
    }

    #[test]
    fn html_unescape_handles_named_and_numeric_entities() {
        assert_eq!(html_unescape("a&amp;b"), "a&b");
        assert_eq!(html_unescape("&#65;&#x42;"), "AB");
        assert_eq!(html_unescape("&unknown;"), "&unknown;");
    }

    #[test]
    fn static_messages_win_over_the_error_text() {
        let message = get_error_message(&error("Invalid", Some("boom")), WEBSITE, ISSUES);
        assert!(message.starts_with("The extension has an invalid manifest."));
        assert!(!message.contains("boom"));
    }

    #[test]
    fn failed_to_start_escapes_the_details() {
        let message = get_error_message(&error("FailedToStart", Some("<x>")), "", "");
        assert!(message.contains("<small>Details: &lt;x&gt;</small>"));
    }

    #[test]
    fn unknown_types_report_their_name() {
        assert_eq!(
            get_error_message(&error("Weird", None), "", ""),
            "Unknown error type: Weird"
        );
    }

    #[test]
    fn operation_errors_pick_their_primary_text() {
        let root = std::path::Path::new("/tmp/exts");
        let cases = [
            (OperationError::Url("x".into()), "Invalid Extension URL"),
            (OperationError::Network("x".into()), "Network Error"),
            (
                OperationError::Manifest("x".into()),
                "Extension Manifest Error",
            ),
            (
                OperationError::Compatibility("x".into()),
                "Version Incompatibility",
            ),
            (
                OperationError::Dependency("x".into()),
                "Dependency Update Failed",
            ),
            (OperationError::Extension("x".into()), "Remove Failed"),
            (OperationError::Other("x".into()), "Install Failed"),
        ];
        for (error, primary) in cases {
            let operation = if primary.starts_with("Dependency") {
                "update"
            } else if primary.starts_with("Remove") {
                "remove"
            } else {
                "install"
            };
            let (text, _) = operation_error_text(&error, "", operation, root);
            assert_eq!(text, primary);
        }
    }
}
