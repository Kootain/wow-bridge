//! Reads a raw RGB24 file `<path> <width> <height>`, runs `wb_proto::optical::locate_beacon`
//! and decodes all active FAST & DATA dynamic lanes, printing a JSON report to stdout.

use std::env;
use std::fs;

use serde_json::json;
use wb_proto::frame::{decode_data_frame, decode_fast_frame};
use wb_proto::lz;
use wb_proto::optical::{decode_lane_bytes, locate_beacon};
use wb_types::capture::RgbImage;
use wb_types::proto::LaneType;

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() == 3 && args[1] == "--decompress-lz-hex" {
        let hex = &args[2];
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let dec = lz::decompress(&bytes).expect("Rust LZ decompress failed");
        println!("{}", to_hex(&dec));
        return;
    }

    if args.len() != 4 {
        eprintln!("Usage: verify_rgb <rgb24_path> <width> <height>");
        std::process::exit(2);
    }
    let path = &args[1];
    let width: u32 = args[2].parse().expect("width");
    let height: u32 = args[3].parse().expect("height");
    let data = fs::read(path).expect("read rgb24");
    assert_eq!(data.len(), (width as usize) * (height as usize) * 3);

    let img = RgbImage {
        width,
        height,
        data,
    };

    let (lock, beacon, cal) = locate_beacon(&img, 75.0).expect("Rust locate_beacon failed");
    let mut fast_out = serde_json::Value::Null;
    let mut data_out = serde_json::Value::Null;

    for lane in &beacon.lanes {
        match lane.lane_type {
            LaneType::Fast => {
                let raw = decode_lane_bytes(&img, lock.x as i32, lock.y as i32, lane, &cal)
                    .expect("decode FAST lane");
                let frame = decode_fast_frame(&raw).expect("parse FAST frame");
                let slots: Vec<_> = frame
                    .slots
                    .iter()
                    .map(|s| {
                        json!({
                            "ns_id": s.ns_id,
                            "slot_id": s.slot_id,
                            "data_hex": to_hex(&s.data),
                        })
                    })
                    .collect();
                fast_out = json!({
                    "layout_gen": frame.layout_gen,
                    "fast_seq": frame.fast_seq,
                    "slots": slots,
                });
            }
            LaneType::Data => {
                let raw = decode_lane_bytes(&img, lock.x as i32, lock.y as i32, lane, &cal)
                    .expect("decode DATA lane");
                let frame = decode_data_frame(&raw).expect("parse DATA frame");
                let pkts: Vec<_> = frame
                    .packets
                    .iter()
                    .map(|p| {
                        json!({
                            "ns_id": p.ns_id,
                            "kind": p.kind as u8,
                            "topic_id": p.topic_id,
                            "status_meta": p.status_meta,
                            "corr_id": p.corr_id,
                            "chunk_idx": p.chunk_idx,
                            "chunk_total": p.chunk_total,
                            "compressed": p.compressed,
                            "is_minipack": p.is_minipack,
                            "payload_hex": to_hex(&p.payload),
                            "msg_crc32": p.msg_crc32,
                        })
                    })
                    .collect();
                data_out = json!({
                    "layout_gen": frame.layout_gen,
                    "pkt_block_seq": frame.pkt_block_seq,
                    "packets": pkts,
                });
            }
            LaneType::AuxRoi => {}
        }
    }

    let report = json!({
        "lock": { "x": lock.x, "y": lock.y, "cell_px": lock.cell_px },
        "beacon": {
            "epoch_id": beacon.epoch_id,
            "ctrl_seq": beacon.ctrl_seq,
            "layout_gen": beacon.layout_gen,
            "lane_count": beacon.lanes.len(),
        },
        "fast": fast_out,
        "data": data_out,
    });
    println!("{}", serde_json::to_string(&report).unwrap());
}
