use sha2::Digest;

const MAX_FILE_NAME: usize = 150;
const MAX_VERSION: usize = 128;

pub fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_FILE_NAME
        && !name.starts_with(['.', ' '])
        && !name.ends_with(['.', ' '])
        && !name.chars().any(is_forbidden)
        && !is_reserved_device(name)
}

/// Inside the folder of a program a leading dot, as in `.config`, hides nothing of this app.
pub fn is_safe_inner_name(name: &str) -> bool {
    is_safe_file_name(name.trim_start_matches('.'))
}

/// The start of the IDs that this app gives to programs that are not in any catalog.
pub const OWN_ID_PREFIX: &str = "usb-toolkit.";

pub fn is_own_id(id: &str) -> bool {
    id.get(..OWN_ID_PREFIX.len()).is_some_and(|start| start.eq_ignore_ascii_case(OWN_ID_PREFIX))
}

/// `kind` tells the source of the program and `text` identifies it there, ignoring case.
pub fn own_id(kind: &str, text: &str) -> String {
    let hash = sha2::Sha256::digest(text.to_uppercase());
    let hash: String = hash[..8].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{OWN_ID_PREFIX}{kind}.{hash}")
}

pub fn is_valid_package_id(id: &str) -> bool {
    let parts = id.split('.').count();
    (2..=8).contains(&parts)
        && is_safe_file_name(id)
        && !id.contains(char::is_whitespace)
        && id.split('.').all(|part| (1..=32).contains(&part.chars().count()))
}

pub fn is_valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.chars().count() <= MAX_VERSION
        && !version.chars().any(is_forbidden)
        && !matches!(version, "." | "..")
}

fn is_forbidden(character: char) -> bool {
    character.is_control()
        || matches!(character, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        || is_text_direction_mark(character)
}

fn is_text_direction_mark(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn is_reserved_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    let numbered = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    numbered.is_some_and(|rest| {
        let mut characters = rest.chars();
        matches!(characters.next(), Some('0'..='9' | '¹' | '²' | '³'))
            && characters.next().is_none()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_vendor_file_names() {
        for name in ["7z2606-x64.exe", "Firefox Setup 162.0.2.exe", "DDU v18.1.5.3_setup.exe"] {
            assert!(is_safe_file_name(name), "{name}");
        }
    }

    #[test]
    fn rejects_malicious_file_names() {
        let long = "a".repeat(MAX_FILE_NAME + 1);
        for name in [
            "",
            ".",
            "..",
            "../a.exe",
            "..\\a.exe",
            "C:\\a.exe",
            "a.exe:stream",
            "a\0.exe",
            "a.exe ",
            "a.exe.",
            ".toolkit",
            "CON",
            "nul.exe",
            "com1.txt",
            "LPT¹",
            "a\u{202e}exe.txt",
            &long,
        ] {
            assert!(!is_safe_file_name(name), "{name:?}");
        }
    }

    #[test]
    fn validates_package_ids() {
        for id in ["7zip.7zip", "Microsoft.VCRedist.2015+.x64", "Allen&Heath.SQMixPad"] {
            assert!(is_valid_package_id(id), "{id}");
        }
        for id in ["", "single", "a..b", "a.b/../../c", "a.b c", "CON.app", "a.b."] {
            assert!(!is_valid_package_id(id), "{id}");
        }
    }

    #[test]
    fn own_ids_are_valid_and_ignore_case() {
        let id = own_id("local", "My tools");
        assert!(is_valid_package_id(&id) && is_own_id(&id), "{id}");
        assert_eq!(id, own_id("local", "MY TOOLS"));
        assert!(is_own_id("USB-Toolkit.local.1") && !is_own_id("Some.App"));
    }

    #[test]
    fn inner_names_can_start_with_a_dot() {
        assert!(is_safe_inner_name(".config") && is_safe_inner_name("a.exe"));
        for name in ["", ".", "..", "...", ".a/b", "..\\a", ".a."] {
            assert!(!is_safe_inner_name(name), "{name}");
        }
    }

    #[test]
    fn validates_versions() {
        for version in ["26.06", "1.1 (Build 140)", "7.0 #63", "12.21.6@162.0.1"] {
            assert!(is_valid_version(version), "{version}");
        }
        for version in ["", "..", "1/../../x", "1\\2", "1\n2"] {
            assert!(!is_valid_version(version), "{version:?}");
        }
    }
}
