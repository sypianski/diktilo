//! Drobne narzędzia bez zewnętrznych crate'ów (TASK-47): czas RFC 3339, identyfikatory
//! w stylu ULID, zwijanie znaków diakrytycznych do wyszukiwania, slug.

use std::hash::{BuildHasher, Hasher};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Data i czas „cywilny” (bez strefy — strefę wybiera wywołujący przez przesunięcie).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
}

impl Civil {
    /// Rozkład chwili `t` przesuniętej o `offset_secs` (0 = UTC).
    pub fn from_system_time(t: SystemTime, offset_secs: i64) -> Self {
        let (secs, millis) = match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_millis()),
            Err(e) => (-(e.duration().as_secs() as i64), 0),
        };
        Self::from_unix(secs + offset_secs, millis)
    }

    /// Rozkład sekund od epoki (algorytm `civil_from_days`, H. Hinnant).
    pub fn from_unix(secs: i64, millis: u32) -> Self {
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Self {
            year,
            month,
            day,
            hour: (sod / 3600) as u32,
            minute: (sod % 3600 / 60) as u32,
            second: (sod % 60) as u32,
            millis,
        }
    }

    /// `2026-10-07`
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// `14-05-09` (dwukropki niebezpieczne w nazwach plików na niektórych systemach).
    pub fn time_for_filename(&self) -> String {
        format!("{:02}-{:02}-{:02}", self.hour, self.minute, self.second)
    }
}

/// Chwila `t` jako RFC 3339 w UTC z milisekundami: `2026-10-07T12:34:56.789Z`.
pub fn rfc3339_utc(t: SystemTime) -> String {
    let c = Civil::from_system_time(t, 0);
    format!(
        "{}T{:02}:{:02}:{:02}.{:03}Z",
        c.date(),
        c.hour,
        c.minute,
        c.second,
        c.millis
    )
}

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const RAND_MASK: u128 = (1u128 << 80) - 1;

static LAST_ID: Mutex<(u64, u128)> = Mutex::new((0, 0));

fn random80() -> u128 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let mut words = [0u64; 2];
    for (i, w) in words.iter_mut().enumerate() {
        // RandomState ma losowe klucze (ziarno z systemu) — wystarczy na unikalność id
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(nanos);
        h.write_u32(std::process::id());
        h.write_usize(i);
        *w = h.finish();
    }
    ((u128::from(words[0]) << 64) | u128::from(words[1])) & RAND_MASK
}

/// Nowy identyfikator w stylu ULID: 26 znaków base32 Crockforda, 48 bitów czasu [ms] +
/// 80 bitów losowych; w obrębie procesu ściśle rosnący (sortowanie = kolejność utworzenia).
pub fn new_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
        & ((1u64 << 48) - 1);
    let (ms, rand) = {
        let mut last = LAST_ID.lock().unwrap_or_else(|e| e.into_inner());
        let next = if ms <= last.0 {
            // ta sama (albo cofnięta) milisekunda — zwiększ część losową
            (last.0, (last.1 + 1) & RAND_MASK)
        } else {
            (ms, random80())
        };
        *last = next;
        next
    };
    let v = (u128::from(ms) << 80) | rand;
    (0..26)
        .rev()
        .map(|i| CROCKFORD[((v >> (i * 5)) & 31) as usize] as char)
        .collect()
}

/// Małe litery bez znaków diakrytycznych (polskie, esperanckie, typowe zachodnie):
/// „Zażółć Gęślą” → „zazolc gesla”. Do wyszukiwania bez rozróżniania wielkości liter.
pub fn fold(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ą' | 'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
            'ć' | 'ç' | 'č' | 'ĉ' => 'c',
            'ę' | 'é' | 'è' | 'ê' | 'ë' | 'ě' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ł' => 'l',
            'ń' | 'ñ' | 'ň' => 'n',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ś' | 'š' | 'ŝ' => 's',
            'ź' | 'ż' | 'ž' => 'z',
            'ú' | 'ù' | 'û' | 'ü' | 'ŭ' | 'ů' => 'u',
            'ý' | 'ÿ' => 'y',
            'ĝ' => 'g',
            'ĥ' => 'h',
            'ĵ' => 'j',
            'ř' => 'r',
            'ť' => 't',
            'ď' => 'd',
            other => other,
        })
        .collect()
}

/// Slug do nazw plików: pierwsze słowa tekstu, ASCII, małe litery, łączniki, ≤ `max` znaków.
/// Pusty tekst → `"notatka"`.
pub fn slug(text: &str, max: usize) -> String {
    let mut out = String::new();
    for word in fold(text).split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let extra = word.len() + usize::from(!out.is_empty());
        if out.len() + extra > max {
            if out.is_empty() {
                out.push_str(&word[..max.min(word.len())]);
            }
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        "notatka".into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn civil_and_rfc3339() {
        assert_eq!(rfc3339_utc(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // 2026-10-07T12:34:56.789Z = 1791376496 s
        let t = UNIX_EPOCH + Duration::from_millis(1_791_376_496_789);
        assert_eq!(rfc3339_utc(t), "2026-10-07T12:34:56.789Z");
        // rok przestępny: 2024-02-29
        let c = Civil::from_unix(1_709_164_800, 0);
        assert_eq!((c.year, c.month, c.day), (2024, 2, 29));
        // przesunięcie strefy przez północ
        let c = Civil::from_unix(1_791_331_200 - 1, 0); // 2026-10-06T23:59:59Z
        assert_eq!(c.date(), "2026-10-06");
        assert_eq!(c.time_for_filename(), "23-59-59");
    }

    #[test]
    fn ids_are_unique_sorted_and_crockford() {
        let ids: Vec<String> = (0..2000).map(|_| new_id()).collect();
        for w in ids.windows(2) {
            assert!(w[0] < w[1], "{} !< {}", w[0], w[1]);
        }
        for id in &ids {
            assert_eq!(id.len(), 26);
            assert!(id.bytes().all(|b| CROCKFORD.contains(&b)), "{id}");
        }
    }

    #[test]
    fn fold_and_slug() {
        assert_eq!(fold("Zażółć GĘŚLĄ jaźń"), "zazolc gesla jazn");
        assert_eq!(fold("Ĉiuĵaŭde"), "ciujaude");
        assert_eq!(
            slug("Zażółć gęślą jaźń, dziś!", 40),
            "zazolc-gesla-jazn-dzis"
        );
        assert_eq!(slug("aaa bbb ccc", 7), "aaa-bbb");
        assert_eq!(slug("!!!", 10), "notatka");
        assert_eq!(slug("abcdefghij", 4), "abcd");
    }
}
