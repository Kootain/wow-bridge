use std::collections::VecDeque;

use wb_types::ipc::{ChannelMetrics, CongestionLevel};

/// Bounded sliding window for O(N log N) exact average and P95 latency statistics.
#[derive(Debug, Clone)]
pub struct RollingWindow {
    cap: usize,
    samples: VecDeque<f32>,
    last: f32,
}

impl RollingWindow {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(4),
            samples: VecDeque::with_capacity(cap.max(4)),
            last: 0.0,
        }
    }

    pub fn push(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.last = value;
        if self.samples.len() >= self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    pub fn last(&self) -> f32 {
        self.last
    }

    pub fn avg(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let sum: f32 = self.samples.iter().copied().sum();
        sum / (self.samples.len() as f32)
    }

    pub fn p95(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut sorted: Vec<f32> = self.samples.iter().copied().collect();
        sorted.sort_by(|a, b| a.total_cmp(b));
        let idx = ((sorted.len() as f32) * 0.95).ceil() as usize;
        sorted[idx.saturating_sub(1).min(sorted.len() - 1)]
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.last = 0.0;
    }
}

/// Evaluate channel congestion level and human-readable reasons from live metrics.
pub fn evaluate_congestion(
    metrics: &mut ChannelMetrics,
    crc_pass_rate: f32,
    recent_lost_blocks: u64,
    recent_addon_drops: u64,
) {
    let mut reasons = Vec::new();
    let mut level = CongestionLevel::None;

    let mut bump = |next: CongestionLevel, reason: String| {
        reasons.push(reason);
        level = match (level, next) {
            (CongestionLevel::Congested, _) | (_, CongestionLevel::Congested) => {
                CongestionLevel::Congested
            }
            (CongestionLevel::Elevated, _) | (_, CongestionLevel::Elevated) => {
                CongestionLevel::Elevated
            }
            _ => CongestionLevel::None,
        };
    };

    if recent_addon_drops > 0 {
        bump(
            CongestionLevel::Congested,
            format!("addon_dropped=+{recent_addon_drops}"),
        );
    }

    if metrics.addon_queue_bytes >= 4096 || metrics.addon_queue_packets >= 32 {
        bump(
            CongestionLevel::Congested,
            format!(
                "addon_queue={}pkts/{}B",
                metrics.addon_queue_packets, metrics.addon_queue_bytes
            ),
        );
    } else if metrics.addon_queue_bytes >= 512 || metrics.addon_queue_packets >= 8 {
        bump(
            CongestionLevel::Elevated,
            format!(
                "addon_queue={}pkts/{}B",
                metrics.addon_queue_packets, metrics.addon_queue_bytes
            ),
        );
    }

    if crc_pass_rate < 0.75 {
        bump(
            CongestionLevel::Congested,
            format!("crc_pass={:.1}%", crc_pass_rate * 100.0),
        );
    } else if crc_pass_rate < 0.90 {
        bump(
            CongestionLevel::Elevated,
            format!("crc_pass={:.1}%", crc_pass_rate * 100.0),
        );
    }

    if recent_lost_blocks >= 3 {
        bump(
            CongestionLevel::Congested,
            format!("lost_blocks=+{recent_lost_blocks}"),
        );
    } else if recent_lost_blocks >= 1 {
        bump(
            CongestionLevel::Elevated,
            format!("lost_blocks=+{recent_lost_blocks}"),
        );
    }

    if metrics.uplink_queue_depth >= 4 {
        bump(
            CongestionLevel::Congested,
            format!("uplink_queue={}", metrics.uplink_queue_depth),
        );
    } else if metrics.uplink_queue_depth >= 2 {
        bump(
            CongestionLevel::Elevated,
            format!("uplink_queue={}", metrics.uplink_queue_depth),
        );
    }

    if metrics.reassembly_in_flight >= 4 {
        bump(
            CongestionLevel::Elevated,
            format!("reassembly_in_flight={}", metrics.reassembly_in_flight),
        );
    }

    if metrics.pipeline_delay_ms_p95 >= 25.0 {
        bump(
            CongestionLevel::Congested,
            format!("pipeline_p95={:.1}ms", metrics.pipeline_delay_ms_p95),
        );
    } else if metrics.pipeline_delay_ms_p95 >= 12.0 {
        bump(
            CongestionLevel::Elevated,
            format!("pipeline_p95={:.1}ms", metrics.pipeline_delay_ms_p95),
        );
    }

    metrics.congestion = level;
    metrics.congestion_reasons = reasons;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolling_window_computes_avg_and_p95() {
        let mut w = RollingWindow::new(20);
        for i in 1..=20 {
            w.push(i as f32);
        }
        assert!((w.avg() - 10.5).abs() < 1e-4);
        assert_eq!(w.p95(), 19.0);
        assert_eq!(w.last(), 20.0);
    }

    #[test]
    fn congestion_classifier_flags_queue_crc_and_loss() {
        let mut m = ChannelMetrics::default();
        evaluate_congestion(&mut m, 1.0, 0, 0);
        assert_eq!(m.congestion, CongestionLevel::None);
        assert!(m.congestion_reasons.is_empty());

        m.addon_queue_bytes = 1024;
        evaluate_congestion(&mut m, 0.88, 0, 0);
        assert_eq!(m.congestion, CongestionLevel::Elevated);
        assert_eq!(m.congestion_reasons.len(), 2);

        m.addon_queue_bytes = 8192;
        evaluate_congestion(&mut m, 0.70, 4, 2);
        assert_eq!(m.congestion, CongestionLevel::Congested);
        assert!(m.congestion_reasons.len() >= 3);
    }
}
