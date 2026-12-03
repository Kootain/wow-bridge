use wb_proto::minipack::MpValue;
use wd_types::{AuctionDumpScheduleState, AuctionMarketHouse, AuctionStatusState};

use super::{mp_to_bool, mp_to_i64, mp_to_json};

/// Decode `State("domain.auction", "status")` supporting Phase 1 2-element array,
/// the extended status array, and the legacy map format.
pub fn decode_auction_status(v: &MpValue) -> Option<AuctionStatusState> {
    match v {
        MpValue::Array(arr) => {
            let flags = arr.first().and_then(mp_to_i64).unwrap_or(0) as u32;
            let owned_count = arr.get(1).and_then(mp_to_i64).unwrap_or(0);
            let open = (flags & 1) != 0;
            let busy = (flags & 2) != 0;
            let throttled = (flags & 4) != 0;

            if arr.len() < 7 {
                return Some(AuctionStatusState {
                    open,
                    busy,
                    throttled,
                    owned_count,
                    implemented: (flags & 8) != 0,
                    ..AuctionStatusState::default()
                });
            }

            Some(AuctionStatusState {
                open,
                busy,
                throttled,
                owned_count,
                implemented: true,
                watching: (flags & 8) != 0,
                watch_paused: (flags & 16) != 0,
                replicate_ready: (flags & 32) != 0,
                replicate_cd_sec: arr.get(2).and_then(mp_to_i64).unwrap_or(0),
                watch_cycle_len: arr.get(3).and_then(mp_to_i64).unwrap_or(0),
                watch_cursor: arr.get(4).and_then(mp_to_i64).unwrap_or(0),
                watch_round: arr.get(5).and_then(mp_to_i64).unwrap_or(0),
                busy_op: arr.get(6).and_then(mp_to_i64).unwrap_or(0),
                dump_phase: arr.get(7).and_then(mp_to_i64).unwrap_or(0),
                dump_processed: arr.get(8).and_then(mp_to_i64).unwrap_or(0),
                dump_total: arr.get(9).and_then(mp_to_i64).unwrap_or(0),
                market_house: arr.get(10).map(|house| decode_market_house(house, open)),
                auction_session: arr
                    .get(11)
                    .map(|session| decode_auction_session(session, open)),
                dump_schedule: arr.get(12).and_then(decode_dump_schedule),
            })
        }
        MpValue::Map(_) => Some(AuctionStatusState {
            open: v.map_get("open").and_then(mp_to_bool).unwrap_or(false),
            busy: v.map_get("busy").and_then(mp_to_bool).unwrap_or(false),
            throttled: v.map_get("throttled").and_then(mp_to_bool).unwrap_or(false),
            owned_count: v.map_get("owned_count").and_then(mp_to_i64).unwrap_or(0),
            implemented: v
                .map_get("implemented")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            watching: v.map_get("watching").and_then(mp_to_bool).unwrap_or(false),
            watch_paused: v
                .map_get("watch_paused")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            replicate_ready: v
                .map_get("replicate_ready")
                .and_then(mp_to_bool)
                .unwrap_or(false),
            replicate_cd_sec: v
                .map_get("replicate_cd_sec")
                .and_then(mp_to_i64)
                .unwrap_or(0),
            watch_cycle_len: v
                .map_get("watch_cycle_len")
                .and_then(mp_to_i64)
                .unwrap_or(0),
            watch_cursor: v.map_get("watch_cursor").and_then(mp_to_i64).unwrap_or(0),
            watch_round: v.map_get("watch_round").and_then(mp_to_i64).unwrap_or(0),
            busy_op: v.map_get("busy_op").and_then(mp_to_i64).unwrap_or(0),
            dump_phase: v.map_get("dump_phase").and_then(mp_to_i64).unwrap_or(0),
            dump_processed: v.map_get("dump_processed").and_then(mp_to_i64).unwrap_or(0),
            dump_total: v.map_get("dump_total").and_then(mp_to_i64).unwrap_or(0),
            market_house: v.map_get("market_house").map(|house| {
                decode_market_house(house, v.map_get("open").and_then(mp_to_bool) == Some(true))
            }),
            auction_session: v.map_get("auction_session").map(|session| {
                decode_auction_session(
                    session,
                    v.map_get("open").and_then(mp_to_bool) == Some(true),
                )
            }),
            dump_schedule: v.map_get("dump_schedule").and_then(decode_dump_schedule),
        }),
        _ => None,
    }
}

fn decode_dump_schedule(value: &MpValue) -> Option<AuctionDumpScheduleState> {
    if !matches!(value, MpValue::Map(_)) {
        return None;
    }
    serde_json::from_value(mp_to_json(value)).ok()
}

fn decode_auction_session(value: &MpValue, open: bool) -> u64 {
    match value {
        MpValue::UInt(session) if open => *session,
        _ => 0,
    }
}

fn decode_market_house(value: &MpValue, open: bool) -> AuctionMarketHouse {
    use AuctionMarketHouse::{Alliance, Horde, Neutral, Unknown};
    if !open {
        return Unknown;
    }
    match value {
        MpValue::UInt(1) => Alliance,
        MpValue::UInt(2) => Horde,
        MpValue::UInt(3) => Neutral,
        MpValue::Str(name) => match name.as_str() {
            "alliance" => Alliance,
            "horde" => Horde,
            "neutral" => Neutral,
            _ => Unknown,
        },
        _ => Unknown,
    }
}
