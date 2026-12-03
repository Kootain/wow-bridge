//! Generates machine-readable golden test vectors under `tests/vectors/*.json`
//! used to cross-verify Rust (`wb-proto`), WoW Lua (`addon/WowBridge`), and Python (`sdk/python`).

use std::fs;
use std::path::PathBuf;

use serde_json::json;
use wb_proto::crc::{crc16_ccitt, crc16_hex, crc32_ieee, crc8_smbus};
use wb_proto::frame::{
    encode_control_beacon, encode_data_frame, encode_fast_frame, RawFastSlot, WirePacket,
};
use wb_proto::lz;
use wb_proto::minipack::{self, MpValue};
use wb_proto::uplink::{encode_call_lines, encode_query_line, encode_sack_lines, encode_sync_line};
use wb_types::proto::{
    CodecKind, ControlBeacon, ControlFlags, LaneDescriptor, LaneType, PacketKind, Priority,
    QuantLevels,
};

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vectors_dir = manifest_dir
        .ancestors()
        .nth(3)
        .expect("repo root")
        .join("tests")
        .join("vectors");
    fs::create_dir_all(&vectors_dir).expect("create tests/vectors");

    // 1. CRC vectors
    let crc_inputs: &[(&str, &[u8])] = &[
        ("empty", b""),
        ("check_123456789", b"123456789"),
        ("utf8_zh", "明亮的小珠".as_bytes()),
        ("binary_edges", &[0x00, 0x01, 0x7F, 0x80, 0xFE, 0xFF]),
    ];
    let crc_json: Vec<_> = crc_inputs
        .iter()
        .map(|(name, data)| {
            json!({
                "name": name,
                "input_hex": to_hex(data),
                "crc8": crc8_smbus(data),
                "crc16": crc16_ccitt(data),
                "crc16_hex": crc16_hex(data),
                "crc32": crc32_ieee(data),
            })
        })
        .collect();
    fs::write(
        vectors_dir.join("crc_vectors.json"),
        serde_json::to_string_pretty(&crc_json).unwrap(),
    )
    .unwrap();

    // 2. MiniPack + Base64Url vectors
    let mp_cases: Vec<(&str, MpValue, serde_json::Value)> = vec![
        ("null", MpValue::Null, json!(null)),
        ("bool_false", MpValue::Bool(false), json!(false)),
        ("bool_true", MpValue::Bool(true), json!(true)),
        ("uint_zero", MpValue::UInt(0), json!(0)),
        ("uint_127", MpValue::UInt(127), json!(127)),
        ("uint_128", MpValue::UInt(128), json!(128)),
        ("uint_max_safe53", MpValue::UInt(9_007_199_254_740_991), json!(9_007_199_254_740_991u64)),
        ("neg_one", MpValue::NegInt(1), json!(-1)),
        ("neg_large", MpValue::NegInt(123_456_789), json!(-123_456_789i64)),
        ("float_pi", MpValue::Float64(std::f64::consts::PI), json!(std::f64::consts::PI)),
        ("str_empty", MpValue::Str("".into()), json!("")),
        ("str_utf8_zh", MpValue::Str("明亮的小珠 #6532".into()), json!("明亮的小珠 #6532")),
        (
            "bytes_raw",
            MpValue::Bytes(vec![0x00, 0xDE, 0xAD, 0xBE, 0xEF, 0xFF]),
            json!({"__bytes_hex__": "00deadbeefff"}),
        ),
        (
            "nested_map",
            MpValue::Map(vec![
                (MpValue::Str("item".into()), MpValue::UInt(6532)),
                (MpValue::Str("count".into()), MpValue::UInt(40)),
                (MpValue::Str("name".into()), MpValue::Str("明亮的小珠".into())),
                (
                    MpValue::Str("tags".into()),
                    MpValue::Array(vec![MpValue::Str("lure".into()), MpValue::Bool(true)]),
                ),
            ]),
            json!({"count": 40, "item": 6532, "name": "明亮的小珠", "tags": ["lure", true]}),
        ),
    ];
    let mp_json: Vec<_> = mp_cases
        .iter()
        .map(|(name, val, jval)| {
            let encoded = minipack::encode(val, true);
            json!({
                "name": name,
                "value": jval,
                "encoded_hex": to_hex(&encoded),
                "base64url": minipack::base64url_encode(&encoded),
            })
        })
        .collect();
    fs::write(
        vectors_dir.join("minipack_vectors.json"),
        serde_json::to_string_pretty(&mp_json).unwrap(),
    )
    .unwrap();

    // 3. LZ-WB v1 vectors
    let lz_inputs: Vec<(&str, Vec<u8>)> = vec![
        ("empty", b"".to_vec()),
        ("short_incompressible", b"abcdef1234".to_vec()),
        ("rle_overlap", vec![b'A'; 128]),
        (
            "structured_repeat",
            "item:6532,name:明亮的小珠,qty:20;".repeat(25).into_bytes(),
        ),
    ];
    let lz_json: Vec<_> = lz_inputs
        .iter()
        .map(|(name, raw)| {
            let comp = lz::compress(raw);
            assert_eq!(lz::decompress(&comp).unwrap(), *raw);
            json!({
                "name": name,
                "raw_hex": to_hex(raw),
                "compressed_hex": to_hex(&comp),
            })
        })
        .collect();
    fs::write(
        vectors_dir.join("lz_vectors.json"),
        serde_json::to_string_pretty(&lz_json).unwrap(),
    )
    .unwrap();

    // 4. Control Beacon + FAST + DATA frame vectors
    let beacon = ControlBeacon {
        proto_ver: 1,
        flags: ControlFlags {
            active: true,
            error: false,
            toggle: true,
            uplink_ready: true,
            cmd_box_open: false,
            chat_open: false,
        },
        epoch_id: 5,
        ctrl_seq: 42,
        layout_gen: 2,
        lanes: vec![
            LaneDescriptor {
                lane_id: 0,
                lane_type: LaneType::Fast,
                levels: QuantLevels::Four,
                cell_px: 4,
                local_cal8: false,
                offset_x_px: 0,
                offset_y_px: 20,
                cols: 20,
                rows: 4,
            },
            LaneDescriptor {
                lane_id: 1,
                lane_type: LaneType::Data,
                levels: QuantLevels::Four,
                cell_px: 4,
                local_cal8: false,
                offset_x_px: 84,
                offset_y_px: 0,
                cols: 32,
                rows: 6,
            },
        ],
    };
    let beacon48 = encode_control_beacon(&beacon);
    let fast_raw = encode_fast_frame(
        2,
        10,
        &[RawFastSlot {
            ns_id: 2,
            slot_id: 1,
            codec: CodecKind::Raw,
            data: vec![0x01, 0x02, 0x03, 0x04],
        }],
    );
    let data_raw = encode_data_frame(
        2,
        7,
        &[WirePacket {
            ns_id: 1,
            kind: PacketKind::Event,
            priority: Priority::High,
            compressed: false,
            is_minipack: true,
            topic_id: 3,
            status_meta: 0,
            corr_id: 12,
            chunk_idx: 0,
            chunk_total: 1,
            payload: minipack::encode(&MpValue::UInt(6532), true),
            msg_crc32: None,
        }],
    );
    let proto_json = json!({
        "control_beacon_48_hex": to_hex(&beacon48),
        "fast_frame_hex": to_hex(&fast_raw),
        "data_frame_hex": to_hex(&data_raw),
    });
    fs::write(
        vectors_dir.join("protocol_vectors.json"),
        serde_json::to_string_pretty(&proto_json).unwrap(),
    )
    .unwrap();

    // 5. Uplink `/wb9` vectors
    let q_line = encode_query_line(
        42,
        &[
            ("wow.kit", "bag.free", b""),
            (
                "wow.kit",
                "item.count",
                &minipack::encode(
                    &MpValue::Map(vec![(MpValue::Str("item".into()), MpValue::UInt(6532))]),
                    true,
                ),
            ),
        ],
    )
    .unwrap();
    let c_lines = encode_call_lines(
        77,
        "wow.kit",
        "trade.accept",
        1,
        &minipack::encode(
            &MpValue::Map(vec![(MpValue::Str("trade".into()), MpValue::UInt(1001))]),
            true,
        ),
    )
    .unwrap();
    let r_lines = encode_sack_lines(88, &[17, 83, 84, 85, 142]).unwrap();
    let sync_line = encode_sync_line(3).unwrap();
    let uplink_json = json!({
        "query_line": q_line,
        "call_lines": c_lines,
        "sack_lines": r_lines,
        "sync_line": sync_line,
    });
    fs::write(
        vectors_dir.join("uplink_vectors.json"),
        serde_json::to_string_pretty(&uplink_json).unwrap(),
    )
    .unwrap();

    println!("Generated golden test vectors in {}", vectors_dir.display());
}
