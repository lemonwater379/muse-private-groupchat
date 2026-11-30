use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::time::{SystemTime, UNIX_EPOCH};

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(char::from(DIGITS[usize::from(byte >> 4)]));
        encoded.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    encoded
}

pub(crate) fn random_hex(byte_count: usize) -> io::Result<String> {
    let mut bytes = vec![0_u8; byte_count];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(encode_hex(&bytes))
}

pub(crate) fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    encode_hex(&hasher.finalize())
}

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0_u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        difference |= left_byte ^ right_byte;
    }
    difference == 0
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn iso_week_number(unix_seconds: u64) -> u32 {
    let days_since_epoch = (unix_seconds / 86_400) as i64;
    let weekday = (days_since_epoch + 3).rem_euclid(7) + 1;
    let thursday = days_since_epoch + (4 - weekday);
    let year = civil_year_from_days(thursday);
    let january_fourth = days_from_civil(year, 1, 4);
    let week_one_monday = january_fourth - (january_fourth + 3).rem_euclid(7);
    ((days_since_epoch - week_one_monday).div_euclid(7) + 1) as u32
}

fn civil_year_from_days(days_since_epoch: i64) -> i64 {
    let shifted_days = days_since_epoch + 719_468;
    let era = shifted_days.div_euclid(146_097);
    let day_of_era = shifted_days - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524
        - day_of_era / 146_096)
        / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let month = shifted_month + if shifted_month < 10 { 3 } else { -9 };
    year_of_era + era * 400 + i64::from(month <= 2)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let adjusted_year = year - i64::from(month <= 2);
    let era = adjusted_year.div_euclid(400);
    let year_of_era = adjusted_year - era * 400;
    let adjusted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * adjusted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

pub(crate) fn iso8601(unix_seconds: u64) -> String {
    let shifted_days = (unix_seconds / 86_400) as i64 + 719_468;
    let era = shifted_days / 146_097;
    let day_of_era = shifted_days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096)
            / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = shifted_month + if shifted_month < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let day_seconds = unix_seconds % 86_400;
    let hour = day_seconds / 3_600;
    let minute = day_seconds % 3_600 / 60;
    let second = day_seconds % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::{constant_time_eq, iso8601, iso_week_number, random_hex, sha256_hex};

    #[test]
    fn hashes_known_sha256_vectors() {
        assert_eq!(
            sha256_hex(&[b"abc"]),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(&[]),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn hashes_salt_and_code_in_order() {
        assert_eq!(
            sha256_hex(&[b"salt", b"code"]),
            "9de3ee6e9ddd58f23a712280d64c4944f121e20034597e9b607e15efca6bab66"
        );
        assert_eq!(sha256_hex(&[b"salt", b"code"]), sha256_hex(&[b"saltcode"]));
        assert_ne!(sha256_hex(&[b"salt", b"code"]), sha256_hex(&[b"code", b"salt"]));
    }

    #[test]
    fn compares_every_hash_position_and_length() {
        let expected = sha256_hex(&[b"token"]);
        let mut first_mismatch = expected.as_bytes().to_vec();
        first_mismatch[0] ^= 1;
        let mut last_mismatch = expected.as_bytes().to_vec();
        last_mismatch[63] ^= 1;
        assert!(constant_time_eq(expected.as_bytes(), expected.as_bytes()));
        assert!(!constant_time_eq(expected.as_bytes(), &first_mismatch));
        assert!(!constant_time_eq(expected.as_bytes(), &last_mismatch));
        assert!(!constant_time_eq(expected.as_bytes(), &expected.as_bytes()[..63]));
        assert!(!constant_time_eq(b"", b"a"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn formats_utc_calendar_boundaries() {
        let cases = [
            (0, "1970-01-01T00:00:00Z"),
            (86_399, "1970-01-01T23:59:59Z"),
            (86_400, "1970-01-02T00:00:00Z"),
            (31_536_000, "1971-01-01T00:00:00Z"),
            (946_684_800, "2000-01-01T00:00:00Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_799, "2000-02-29T23:59:59Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_709_164_800, "2024-02-29T00:00:00Z"),
            (1_709_251_200, "2024-03-01T00:00:00Z"),
            (1_795_824_000, "2026-11-28T00:00:00Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ];
        for (unix_seconds, expected) in cases {
            assert_eq!(iso8601(unix_seconds), expected);
        }
    }

    #[test]
    fn calculates_iso_week_numbers_across_year_boundaries() {
        let cases = [
            (1_609_372_800, 53),
            (1_609_718_400, 1),
            (1_610_323_200, 2),
            (1_610_928_000, 3),
            (1_611_532_800, 4),
            (1_703_462_400, 52),
            (1_704_067_200, 1),
        ];
        for (unix_seconds, expected) in cases {
            assert_eq!(iso_week_number(unix_seconds), expected);
        }
    }

    #[test]
    fn generates_independent_lowercase_hex_secrets() {
        let first = random_hex(32).expect("read random secret");
        let second = random_hex(32).expect("read another random secret");
        assert_eq!(first.len(), 64);
        assert_eq!(second.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_ne!(first, second);
    }
}
