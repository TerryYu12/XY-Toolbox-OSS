//! Derive display values from session state and allow-listed account detail fields.

pub const LANE_TITLES: [&str; 3] = ["运行中", "已完成", "空闲与其他"];

pub fn session_badge(status: Option<&str>) -> &'static str {
    match status {
        Some("running") => "运行中",
        Some("completed" | "done" | "success") => "已完成",
        Some("idle") => "空闲",
        Some("failed" | "error") => "异常",
        Some("cancelled" | "aborted") => "已停止",
        _ => "未知",
    }
}

pub fn session_lane(active: bool, badge: &str) -> usize {
    if active {
        return 0;
    }
    match badge {
        "已完成" => 1,
        _ => 2,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerCount {
    pub label: &'static str,
    pub running: usize,
    pub total: usize,
}

/// Input source indices match MainWindow's existing agent filter.
pub fn worker_counts(rows: impl IntoIterator<Item = (i32, bool)>) -> [WorkerCount; 4] {
    let mut counts = ["Codex", "Antigravity", "Claude", "其他"].map(|label| WorkerCount {
        label,
        running: 0,
        total: 0,
    });
    for (source, active) in rows {
        let index = match source {
            1..=3 => (source - 1) as usize,
            _ => 3,
        };
        counts[index].total += 1;
        if active {
            counts[index].running += 1;
        }
    }
    counts
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum PoolState {
    Unknown = 0,
    In = 1,
    Out = 2,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PoolCounts {
    pub in_pool: usize,
    pub out_of_pool: usize,
    pub unknown: usize,
}

pub fn pool_counts(states: impl IntoIterator<Item = i32>) -> PoolCounts {
    let mut counts = PoolCounts::default();
    for state in states {
        match state {
            1 => counts.in_pool += 1,
            2 => counts.out_of_pool += 1,
            _ => counts.unknown += 1,
        }
    }
    counts
}

fn field<'a>(detail: &'a str, label: &str) -> Option<&'a str> {
    detail.lines().find_map(|line| {
        let (key, value) = line.trim().split_once(['　', '：'])?;
        (key == label && !value.trim().is_empty()).then_some(value.trim())
    })
}

pub fn pool_state(detail: &str) -> PoolState {
    // 号池 is the explicit membership field. OpenCode reports membership as router sync.
    match field(detail, "号池").or_else(|| field(detail, "已同步到路由")) {
        Some("是") => PoolState::In,
        Some("否") => PoolState::Out,
        _ => PoolState::Unknown,
    }
}

fn number<'a>(detail: &'a str, label: &str) -> Option<&'a str> {
    field(detail, label).filter(|value| value.parse::<f64>().is_ok_and(|v| v.is_finite() && v >= 0.0))
}

/// Leave a KPI blank when a source has no comparable count or the sum overflows.
pub fn usage_totals<'a>(
    details: impl IntoIterator<Item = &'a str>,
) -> (Option<u64>, Option<u64>) {
    let mut details = details.into_iter().peekable();
    if details.peek().is_none() {
        return (None, None);
    }
    details.fold((Some(0_u64), Some(0_u64)), |(requests, tokens), detail| {
        let add = |total: Option<u64>, label| {
            total?.checked_add(field(detail, label)?.parse::<u64>().ok()?)
        };
        (add(requests, "请求"), add(tokens, "Token"))
    })
}

pub fn usage_badge(detail: &str) -> String {
    if field(detail, "额度已耗尽") == Some("是") {
        return "额度已耗尽".into();
    }
    for (field, label, suffix) in [
        ("剩余额度", "剩余", ""),
        ("主窗口已用 %", "已用", "%"),
        ("额度已用 %", "已用", "%"),
        ("5 小时已用", "5 小时已用", ""),
        ("请求", "请求", " 次"),
        ("今日请求", "今日", " 次请求"),
        ("Token", "Token", ""),
        ("额度", "额度", ""),
    ] {
        if let Some(value) = number(detail, field) {
            return format!("{label} {value}{suffix}");
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_totals_remain_distinct_from_running_counts() {
        let counts = worker_counts([(1, true), (1, false), (2, false), (3, true), (99, true)]);
        assert_eq!(counts.map(|w| w.label), ["Codex", "Antigravity", "Claude", "其他"]);
        assert_eq!(counts.map(|w| (w.running, w.total)), [(1, 2), (0, 1), (1, 1), (1, 1)]);
        assert_eq!(worker_counts([]).map(|w| w.total), [0; 4]);
    }

    #[test]
    fn statuses_keep_idle_stopped_and_unknown_distinct() {
        for (status, badge, lane) in [
            (Some("running"), "运行中", 0),
            (Some("success"), "已完成", 1),
            (Some("idle"), "空闲", 2),
            (Some("aborted"), "已停止", 2),
            (Some("error"), "异常", 2),
            (None, "未知", 2),
        ] {
            assert_eq!(session_badge(status), badge);
            assert_eq!(session_lane(status == Some("running"), badge), lane);
        }
    }

    #[test]
    fn pool_counts_use_observed_membership_instead_of_intent() {
        let details = [
            "分发意图　是\r\n号池　否\r\n已同步到路由　是",
            "已同步到路由　是",
            "分发意图　是",
            "号池　未知\n已同步到路由　是",
        ];
        assert_eq!(
            pool_counts(details.map(|detail| pool_state(detail) as i32)),
            PoolCounts { in_pool: 1, out_of_pool: 1, unknown: 2 },
        );
        assert_eq!(pool_counts([]), PoolCounts::default());
    }

    #[test]
    fn usage_badges_preserve_zero_and_skip_invalid_fields() {
        assert_eq!(usage_badge("剩余额度　0"), "剩余 0");
        assert_eq!(usage_badge("剩余额度　无数据\n主窗口已用 %　31"), "已用 31%");
        assert_eq!(usage_badge("请求：12\nToken：400"), "请求 12 次");
        assert_eq!(usage_badge("额度已用 %　95"), "已用 95%");
        assert_eq!(usage_badge("额度已耗尽　是\n剩余额度　0"), "额度已耗尽");
        assert_eq!(usage_badge("额度　-1\n剩余额度　NaN\nToken：Infinity"), "");
        assert_eq!(usage_badge("额度　not-a-number\n凭据　1234"), "");
    }

    #[test]
    fn usage_kpis_keep_missing_and_measured_zero_distinct() {
        assert_eq!(usage_totals([]), (None, None));
        assert_eq!(usage_totals(["请求：0\nToken：0"]), (Some(0), Some(0)));
        assert_eq!(
            usage_totals(["请求：12\nToken：无数据", "请求：8\nToken：3"]),
            (Some(20), None),
        );
        assert_eq!(
            usage_totals(["请求：18446744073709551615", "请求：1"]),
            (None, None),
        );
    }
}
