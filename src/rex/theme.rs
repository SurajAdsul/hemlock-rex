//! Rex's theme, read from the Mac app's preferences, so the diff blends
//! its line tints into the real background: Rex 1.0.1 doesn't answer the
//! terminal's background question (OSC 11). Read only, through
//! CFPreferences, so a theme switched a moment ago shows.
//!
//! The preferences are only the theme on screen when the Rex app on this
//! Mac shows the pane; a pane another machine's app shows gets this Mac's
//! theme (leaf asks Rex which app shows it; HemLock doesn't yet).

use serde_json::Value;

/// A theme's background and ANSI colours, as RGB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Colours {
    pub background: [u8; 3],
    pub ansi: [Option<[u8; 3]>; 16],
}

#[cfg(target_os = "macos")]
const DOMAIN: &str = "com.superlogical.rex";
/// Rex's built-in themes, inside the app.
#[cfg(target_os = "macos")]
const CATALOG: &str =
    "Contents/Resources/SuperUI_SuperDesignTokens.bundle/Contents/Resources/themes.json";
#[cfg(target_os = "macos")]
const APPS: [&str; 2] = ["Rex.app", "Rex Beta.app"];

/// The theme Rex shows, when this runs in a Rex pane on a Mac and its
/// preferences can be read.
#[cfg(target_os = "macos")]
pub fn active() -> Option<Colours> {
    std::env::var_os("REX_BLOCK")?;
    let text = |key: &str| prefs::read(DOMAIN, key).and_then(prefs::Pref::into_text);
    let light = match text("Workspace.appearance").as_deref() {
        Some("light") => true,
        Some("dark") => false,
        // macOS sets AppleInterfaceStyle only in dark mode.
        _ => prefs::read_global("AppleInterfaceStyle")
            .and_then(prefs::Pref::into_text)
            .is_none_or(|style| style != "Dark"),
    };
    let id = text(if light {
        "Workspace.lightThemeID"
    } else {
        "Workspace.darkThemeID"
    })?;
    let custom = prefs::read(DOMAIN, "Workspace.customThemes")
        .and_then(prefs::Pref::into_data)
        .and_then(|data| serde_json::from_slice::<Value>(&data).ok());
    if let Some(theme) = custom.as_ref().and_then(|themes| custom_theme(themes, &id)) {
        return Some(theme);
    }
    catalog()?
        .iter()
        .find_map(|entry| catalog_theme(entry, &id))
}

#[cfg(not(target_os = "macos"))]
pub fn active() -> Option<Colours> {
    None
}

#[cfg(target_os = "macos")]
fn catalog() -> Option<Vec<Value>> {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let path = std::iter::once(std::path::PathBuf::from("/Applications"))
        .chain(home.map(|h| h.join("Applications")))
        .flat_map(|dir| APPS.map(|app| dir.join(app).join(CATALOG)))
        .find(|path| path.is_file())?;
    match serde_json::from_slice(&std::fs::read(path).ok()?).ok()? {
        Value::Array(entries) => Some(entries),
        _ => None,
    }
}

/// A built-in theme: hex colours under `source`.
fn catalog_theme(entry: &Value, id: &str) -> Option<Colours> {
    if entry.get("id")?.as_str()? != id {
        return None;
    }
    let source = entry.get("source")?;
    Some(Colours {
        background: hex(source.get("background")?.as_str()?)?,
        ansi: std::array::from_fn(|n| hex(source.get("ansi")?.get(n)?.as_str()?)),
    })
}

/// A theme the user made or imported: `{red, green, blue, colorSpace}`
/// colours under `palette`, with hand-picked ANSI colours in
/// `paletteOverrides`.
fn custom_theme(themes: &Value, id: &str) -> Option<Colours> {
    let entry = themes
        .as_array()?
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
    let palette = entry.get("palette")?;
    let ansi = |n: usize| {
        let overridden = palette
            .get("paletteOverrides")
            .and_then(|o| o.get(n.to_string()));
        stored(overridden.or_else(|| palette.get("ansi")?.get(n))?)
    };
    Some(Colours {
        background: stored(palette.get("background")?)?,
        ansi: std::array::from_fn(ansi),
    })
}

/// `#RRGGBB` or `RRGGBB`.
fn hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#').unwrap_or(text);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// A colour stored as 0-1 channels, in sRGB or Display P3.
fn stored(colour: &Value) -> Option<[u8; 3]> {
    let channel = |name: &str| colour.get(name)?.as_f64();
    let rgb = [channel("red")?, channel("green")?, channel("blue")?];
    let p3 = colour
        .get("colorSpace")
        .and_then(Value::as_str)
        .is_some_and(|space| space.to_ascii_lowercase().contains("p3"));
    let rgb = if p3 { p3_to_srgb(rgb) } else { rgb };
    Some(rgb.map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8))
}

/// Display P3 to sRGB: both share sRGB's transfer curve, so decode,
/// convert the primaries, and encode again, clipping what sRGB can't show.
fn p3_to_srgb(rgb: [f64; 3]) -> [f64; 3] {
    let decode = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |c: f64| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }
    };
    let [r, g, b] = rgb.map(decode);
    [
        encode(1.224_940_2 * r - 0.224_940_4 * g),
        encode(-0.042_056_9 * r + 1.042_057_1 * g),
        encode(-0.019_637_6 * r - 0.078_636_1 * g + 1.098_273_5 * b),
    ]
}

/// Reading preferences through CoreFoundation. Nothing here writes them.
#[cfg(target_os = "macos")]
mod prefs {
    use std::ffi::c_void;

    type CFTypeRef = *const c_void;
    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFPreferencesAnyApplication: CFStringRef;
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external: u8,
        ) -> CFStringRef;
        fn CFPreferencesCopyAppValue(key: CFStringRef, app: CFStringRef) -> CFTypeRef;
        fn CFGetTypeID(cf: CFTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFStringGetLength(s: CFStringRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, encoding: u32) -> isize;
        fn CFStringGetCString(s: CFStringRef, buf: *mut u8, size: isize, encoding: u32) -> u8;
        fn CFDataGetLength(data: CFTypeRef) -> isize;
        fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
        fn CFRelease(cf: CFTypeRef);
    }

    /// A CoreFoundation object this side owns, released on drop.
    struct Owned(CFTypeRef);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: created or copied by a CF call that hands over ownership.
            unsafe { CFRelease(self.0) }
        }
    }

    fn string(text: &str) -> Option<Owned> {
        let len = isize::try_from(text.len()).ok()?;
        // SAFETY: the bytes are valid UTF-8 for `len` bytes, copied by CF.
        let s = unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), len, UTF8, 0) };
        (!s.is_null()).then_some(Owned(s))
    }

    pub enum Pref {
        Text(String),
        Data(Vec<u8>),
        Other,
    }

    impl Pref {
        pub fn into_text(self) -> Option<String> {
            match self {
                Pref::Text(text) => Some(text),
                _ => None,
            }
        }

        pub fn into_data(self) -> Option<Vec<u8>> {
            match self {
                Pref::Data(data) => Some(data),
                _ => None,
            }
        }
    }

    pub fn read(domain: &str, key: &str) -> Option<Pref> {
        let domain = string(domain)?;
        copy(key, domain.0)
    }

    pub fn read_global(key: &str) -> Option<Pref> {
        // SAFETY: a constant CF string the framework owns.
        copy(key, unsafe { kCFPreferencesAnyApplication })
    }

    fn copy(key: &str, app: CFStringRef) -> Option<Pref> {
        let key = string(key)?;
        // SAFETY: both are live CF strings; the copy is ours to release.
        let value = unsafe { CFPreferencesCopyAppValue(key.0, app) };
        if value.is_null() {
            return None;
        }
        let value = Owned(value);
        // SAFETY: `value` is a live CF object, checked by type before use.
        unsafe {
            let kind = CFGetTypeID(value.0);
            if kind == CFStringGetTypeID() {
                let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(value.0), UTF8) + 1;
                let mut buf = vec![0u8; usize::try_from(size).ok()?];
                if CFStringGetCString(value.0, buf.as_mut_ptr(), size, UTF8) == 0 {
                    return None;
                }
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                buf.truncate(end);
                Some(Pref::Text(String::from_utf8(buf).ok()?))
            } else if kind == CFDataGetTypeID() {
                let len = usize::try_from(CFDataGetLength(value.0)).ok()?;
                let ptr = CFDataGetBytePtr(value.0);
                if ptr.is_null() {
                    return Some(Pref::Data(Vec::new()));
                }
                Some(Pref::Data(std::slice::from_raw_parts(ptr, len).to_vec()))
            } else {
                Some(Pref::Other)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_built_in_theme_is_found_by_id() {
        let entry = json!({
            "id": "charcoal-atelier",
            "source": { "background": "#161616", "ansi": ["#222222", "#d96a4d", "#9aab84"] }
        });
        assert_eq!(catalog_theme(&entry, "other"), None);
        let theme = catalog_theme(&entry, "charcoal-atelier").unwrap();
        assert_eq!(theme.background, [0x16, 0x16, 0x16]);
        assert_eq!(theme.ansi[1], Some([0xd9, 0x6a, 0x4d]));
        assert_eq!(theme.ansi[3], None);
    }

    #[test]
    fn a_custom_theme_takes_its_overrides_and_converts_display_p3() {
        let grey = |v: f64| json!({ "red": v, "green": v, "blue": v, "colorSpace": "srgb" });
        let themes = json!([{ "id": "mine", "palette": {
            "background": grey(1.0),
            "ansi": [grey(0.0), grey(0.2), grey(0.4)],
            "paletteOverrides": { "2": { "red": 1.0, "green": 0.0, "blue": 0.0, "colorSpace": "displayP3" } }
        } }]);
        assert_eq!(custom_theme(&themes, "missing"), None);
        let theme = custom_theme(&themes, "mine").unwrap();
        assert_eq!(theme.background, [255, 255, 255]);
        assert_eq!(theme.ansi[1], Some([51, 51, 51]));
        assert_eq!(theme.ansi[2], Some([255, 0, 0]), "P3 red clips to sRGB red");
        assert_eq!(theme.ansi[4], None);
    }

    #[test]
    fn hex_colours_need_six_digits() {
        assert_eq!(hex("#0c0c0e"), Some([12, 12, 14]));
        assert_eq!(hex("0c0c0e"), Some([12, 12, 14]));
        assert_eq!(hex("#fff"), None);
        assert_eq!(hex("#zzzzzz"), None);
    }
}
