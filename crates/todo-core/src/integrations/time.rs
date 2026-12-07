//! 禅道日期/时间归一化。
//!
//! 禅道 API 可能返回 `Y-m-d`、`Y-m-d H:i:s` 或带偏移的 RFC3339。这里按站点
//! 明确时区解释“无偏移”的本地时间，统一转成 UTC RFC3339 存库；原始值仍保留在
//! 远端快照里。零日期与空值视为“没有值”，非法值返回明确警告，不静默忽略。

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;

#[derive(Clone, Debug)]
pub enum SiteTimeZone {
    Iana(Tz),
    Fixed(FixedOffset),
}

impl SiteTimeZone {
    /// 解析站点时区：IANA 名（Asia/Shanghai、UTC…）或 `+08:00` / `-0500`。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let name = raw.trim();
        let name = if name.is_empty() {
            "Asia/Shanghai"
        } else {
            name
        };
        if let Ok(tz) = name.parse::<Tz>() {
            return Ok(SiteTimeZone::Iana(tz));
        }
        if let Some(offset) = parse_fixed_offset(name) {
            return Ok(SiteTimeZone::Fixed(offset));
        }
        Err(format!(
            "无法识别站点时区「{}」；请填写 IANA 名（如 Asia/Shanghai）或 +08:00",
            name
        ))
    }

    pub fn default_shanghai() -> Self {
        SiteTimeZone::Iana(chrono_tz::Asia::Shanghai)
    }

    fn local_to_utc(&self, naive: NaiveDateTime) -> Result<DateTime<Utc>, String> {
        match self {
            SiteTimeZone::Iana(tz) => match tz.from_local_datetime(&naive) {
                chrono::LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
                chrono::LocalResult::Ambiguous(a, _b) => Ok(a.with_timezone(&Utc)),
                chrono::LocalResult::None => {
                    Err(format!("本地时间 {} 在站点时区不存在（夏令时跳变）", naive))
                }
            },
            SiteTimeZone::Fixed(offset) => offset
                .from_local_datetime(&naive)
                .single()
                .map(|dt| dt.with_timezone(&Utc))
                .ok_or_else(|| format!("本地时间 {} 无法按固定偏移解释", naive)),
        }
    }
}

fn parse_fixed_offset(raw: &str) -> Option<FixedOffset> {
    let s = raw.trim();
    let s = s
        .strip_prefix("UTC")
        .or_else(|| s.strip_prefix("GMT"))
        .unwrap_or(s)
        .trim();
    let (sign, rest) = match s.chars().next()? {
        '+' => (1, &s[1..]),
        '-' => (-1, &s[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| c.is_ascii_digit()).collect();
    let (hours, minutes) = match digits.len() {
        1 | 2 => (digits.parse::<i32>().ok()?, 0),
        3 => (digits[..1].parse().ok()?, digits[1..].parse().ok()?),
        4 => (digits[..2].parse().ok()?, digits[2..].parse().ok()?),
        _ => return None,
    };
    if hours > 23 || minutes > 59 {
        return None;
    }
    FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60))
}

/// 解析结果：`utc` 为归一化后的 UTC，`warning` 为非法值/时区问题的明确提示。
#[derive(Clone, Debug, Default)]
pub struct ParsedRemoteTime {
    pub utc: Option<DateTime<Utc>>,
    pub warning: Option<String>,
}

impl ParsedRemoteTime {
    pub fn normalized(&self) -> Option<String> {
        self.utc
            .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
    }
}

fn is_zero_date(s: &str) -> bool {
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return false;
    }
    // 0000-00-00 / 0000-00-00 00:00:00 / 0000-00-00T00:00:00
    digits.len() >= 8 && digits.chars().all(|c| c == '0')
}

/// 解析禅道时间。空值与零日期返回 None（不告警）；无法解析返回 None + warning。
pub fn parse_remote_datetime(raw: Option<&str>, tz: &SiteTimeZone) -> ParsedRemoteTime {
    let Some(raw) = raw else {
        return ParsedRemoteTime::default();
    };
    let s = raw.trim();
    if s.is_empty() {
        return ParsedRemoteTime::default();
    }
    if is_zero_date(s) {
        return ParsedRemoteTime::default();
    }

    // 带偏移的 RFC3339：按原偏移解析后转 UTC。
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return ParsedRemoteTime {
            utc: Some(dt.with_timezone(&Utc)),
            warning: None,
        };
    }

    // 常见无偏移格式。
    let naive_formats = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
    ];
    for fmt in naive_formats {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return match tz.local_to_utc(naive) {
                Ok(utc) => ParsedRemoteTime {
                    utc: Some(utc),
                    warning: None,
                },
                Err(w) => ParsedRemoteTime {
                    utc: None,
                    warning: Some(format!("{}：{}", raw, w)),
                },
            };
        }
    }

    // 纯日期：按站点时区当天 00:00 解释。
    for fmt in ["%Y-%m-%d", "%Y/%m/%d"] {
        if let Ok(date) = NaiveDate::parse_from_str(s, fmt) {
            let naive = match date.and_hms_opt(0, 0, 0) {
                Some(v) => v,
                None => {
                    return ParsedRemoteTime {
                        utc: None,
                        warning: Some(format!("{}：日期无效", raw)),
                    }
                }
            };
            return match tz.local_to_utc(naive) {
                Ok(utc) => ParsedRemoteTime {
                    utc: Some(utc),
                    warning: None,
                },
                Err(w) => ParsedRemoteTime {
                    utc: None,
                    warning: Some(format!("{}：{}", raw, w)),
                },
            };
        }
    }

    ParsedRemoteTime {
        utc: None,
        warning: Some(format!("无法解析禅道时间「{}」", raw)),
    }
}

/// 两个 UTC 时间之间的分钟数（四舍五入，非负）。
pub fn minutes_between(start: Option<DateTime<Utc>>, end: Option<DateTime<Utc>>) -> Option<i32> {
    let (start, end) = (start?, end?);
    let seconds = (end - start).num_seconds();
    Some(((seconds as f64) / 60.0).round().max(0.0) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_date_forms_in_site_timezone() {
        let tz = SiteTimeZone::parse("Asia/Shanghai").unwrap();
        assert_eq!(
            parse_remote_datetime(Some("2026-01-01"), &tz)
                .normalized()
                .as_deref(),
            Some("2025-12-31T16:00:00Z")
        );
        assert_eq!(
            parse_remote_datetime(Some("2026-01-01 12:30:00"), &tz)
                .normalized()
                .as_deref(),
            Some("2026-01-01T04:30:00Z")
        );
        assert_eq!(
            parse_remote_datetime(Some("2026-01-01T12:30:00+08:00"), &tz)
                .normalized()
                .as_deref(),
            Some("2026-01-01T04:30:00Z")
        );
    }

    #[test]
    fn zero_and_invalid_values_are_explicit() {
        let tz = SiteTimeZone::default_shanghai();
        assert!(parse_remote_datetime(Some("0000-00-00 00:00:00"), &tz)
            .utc
            .is_none());
        assert!(parse_remote_datetime(None, &tz).warning.is_none());
        let bad = parse_remote_datetime(Some("不是日期"), &tz);
        assert!(bad.utc.is_none());
        assert!(bad.warning.is_some());
    }

    #[test]
    fn cross_midnight_elapsed_is_correct() {
        let tz = SiteTimeZone::default_shanghai();
        let start = parse_remote_datetime(Some("2026-01-01 23:30:00"), &tz).utc;
        let end = parse_remote_datetime(Some("2026-01-02 00:30:00"), &tz).utc;
        assert_eq!(minutes_between(start, end), Some(60));
    }

    #[test]
    fn fixed_offset_is_supported() {
        let tz = SiteTimeZone::parse("+08:00").unwrap();
        assert_eq!(
            parse_remote_datetime(Some("2026-01-01 00:00:00"), &tz)
                .normalized()
                .as_deref(),
            Some("2025-12-31T16:00:00Z")
        );
    }
}
