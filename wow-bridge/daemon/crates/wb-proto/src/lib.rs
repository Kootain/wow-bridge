//! Pure-Rust optical PHY, calibration, framing, MiniPack, LZ-WB, reassembly, dedup, SACK & `/wb9` codec.

pub mod crc;
pub mod frame;
pub mod lz;
pub mod minipack;
pub mod optical;
pub mod reassembly;
pub mod uplink;

#[cfg(test)]
mod tests {
    use wb_types::capture::RgbImage;
    use wb_types::proto::{
        CodecKind, ControlBeacon, ControlFlags, LaneDescriptor, LaneType, PacketKind, Priority,
        QuantLevels,
    };

    use crate::crc::{crc32_ieee, crc8_smbus};
    use crate::frame::{
        decode_control_beacon, decode_data_frame, decode_fast_frame, encode_control_beacon,
        encode_data_frame, encode_fast_frame, RawFastSlot, WirePacket,
    };
    use crate::lz;
    use crate::minipack::{self, MpValue};
    use crate::optical::{
        decode_lane_bytes, locate_beacon, render_beacon_image, render_lane_image,
    };
    use crate::reassembly::DataReassembler;
    use crate::uplink::{encode_call_lines, encode_query_line, encode_sack_lines, format_sack_ranges};

    #[test]
    fn minipack_and_base64url_roundtrip() {
        let val = MpValue::Map(vec![
            (MpValue::Str("null".into()), MpValue::Null),
            (MpValue::Str("flag".into()), MpValue::Bool(true)),
            (MpValue::Str("neg".into()), MpValue::int(-123456)),
            (MpValue::Str("big".into()), MpValue::UInt(9_007_199_254_740_991)),
            (MpValue::Str("pi".into()), MpValue::Float64(std::f64::consts::PI)),
            (MpValue::Str("zh".into()), MpValue::Str("明亮的小珠".into())),
            (MpValue::Str("bin".into()), MpValue::Bytes(vec![0, 1, 255, 128])),
            (
                MpValue::Str("arr".into()),
                MpValue::Array(vec![MpValue::UInt(1), MpValue::Bool(false)]),
            ),
        ]);
        let enc = minipack::encode(&val, true);
        let dec = minipack::decode(&enc).expect("decode");
        assert_eq!(dec.map_get("zh").and_then(|v| v.as_str()), Some("明亮的小珠"));
        assert_eq!(
            dec.map_get("big").and_then(|v| v.as_u64()),
            Some(9_007_199_254_740_991)
        );
        let b64 = minipack::base64url_encode(&enc);
        assert!(!b64.contains('='));
        assert_eq!(minipack::base64url_decode(&b64).unwrap(), enc);
    }

    #[test]
    fn lz_roundtrip_and_rle() {
        let input = "AAAAABBBBBCCCCC明亮的小珠".repeat(40).into_bytes();
        let comp = lz::compress(&input);
        assert!(comp.len() < input.len() / 2);
        let dec = lz::decompress(&comp).expect("decompress");
        assert_eq!(dec, input);
    }

    #[test]
    fn optical_control_beacon_and_dynamic_lanes_under_p3_distortion() {
        let fast_lane = LaneDescriptor {
            lane_id: 0,
            lane_type: LaneType::Fast,
            levels: QuantLevels::Four,
            cell_px: 4,
            local_cal8: false,
            offset_x_px: 0,
            offset_y_px: 20,
            cols: 20,
            rows: 4,
        };
        let data_lane = LaneDescriptor {
            lane_id: 1,
            lane_type: LaneType::Data,
            levels: QuantLevels::Eight,
            cell_px: 4,
            local_cal8: true,
            offset_x_px: 84,
            offset_y_px: 0,
            cols: 40,
            rows: 10,
        };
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
            epoch_id: 7,
            ctrl_seq: 123,
            layout_gen: 3,
            lanes: vec![fast_lane, data_lane],
        };
        let b48 = encode_control_beacon(&beacon);
        assert_eq!(decode_control_beacon(&b48).unwrap(), beacon);

        let fast_raw = encode_fast_frame(
            3,
            55,
            &[RawFastSlot {
                ns_id: 2,
                slot_id: 1,
                codec: CodecKind::Raw,
                data: vec![0xDE, 0xAD, 0xBE, 0xEF],
            }],
        );
        let pkt = WirePacket {
            ns_id: 1,
            kind: PacketKind::Stream,
            priority: Priority::High,
            compressed: false,
            is_minipack: true,
            topic_id: 4,
            status_meta: 1,
            corr_id: 99,
            chunk_idx: 0,
            chunk_total: 1,
            payload: minipack::encode(&MpValue::Str("hello 拍卖行".into()), true),
            msg_crc32: None,
        };
        let data_raw = encode_data_frame(3, 12, std::slice::from_ref(&pkt));

        // Composite onto synthetic 400x200 desktop with simulated Display P3 cross-channel matrix + gamma
        let mut desktop = RgbImage::new_filled(400, 200, [20, 24, 30]);
        let b_img = render_beacon_image(&beacon, 4);
        let f_img = render_lane_image(&fast_lane, &fast_raw);
        let d_img = render_lane_image(&data_lane, &data_raw);

        let blit = |dst: &mut RgbImage, src: &RgbImage, ox: u32, oy: u32| {
            for y in 0..src.height {
                for x in 0..src.width {
                    dst.set_pixel(ox + x, oy + y, src.pixel(x, y));
                }
            }
        };
        blit(&mut desktop, &b_img, 16, 12);
        blit(&mut desktop, &f_img, 16, 32);
        blit(&mut desktop, &d_img, 100, 12);

        // Apply simulated Display P3 wide-gamut mixing + gamma 1.15 across entire desktop
        for chunk in desktop.data.as_chunks_mut::<3>().0 {
            let r = (f32::from(chunk[0]) / 255.0).powf(2.2);
            let g = (f32::from(chunk[1]) / 255.0).powf(2.2);
            let b = (f32::from(chunk[2]) / 255.0).powf(2.2);
            let nr = (0.86 * r + 0.12 * g + 0.02 * b).clamp(0.0, 1.0).powf(1.0 / 2.5);
            let ng = (0.04 * r + 0.90 * g + 0.06 * b).clamp(0.0, 1.0).powf(1.0 / 2.5);
            let nb = (0.01 * r + 0.08 * g + 0.91 * b).clamp(0.0, 1.0).powf(1.0 / 2.5);
            chunk[0] = (nr * 255.0).round() as u8;
            chunk[1] = (ng * 255.0).round() as u8;
            chunk[2] = (nb * 255.0).round() as u8;
        }

        let (lock, dec_beacon, cal) = locate_beacon(&desktop, 80.0).expect("locate beacon");
        assert_eq!((lock.x, lock.y, lock.cell_px), (16, 12, 4));
        assert_eq!(dec_beacon, beacon);

        let f_bytes = decode_lane_bytes(&desktop, lock.x as i32, lock.y as i32, &dec_beacon.lanes[0], &cal).unwrap();
        let dec_fast = decode_fast_frame(&f_bytes).unwrap();
        assert_eq!(dec_fast.fast_seq, 55);
        assert_eq!(dec_fast.slots[0].data, vec![0xDE, 0xAD, 0xBE, 0xEF]);

        let d_bytes = decode_lane_bytes(&desktop, lock.x as i32, lock.y as i32, &dec_beacon.lanes[1], &cal).unwrap();
        let dec_data = decode_data_frame(&d_bytes).unwrap();
        assert_eq!(dec_data.pkt_block_seq, 12);
        assert_eq!(dec_data.packets, vec![pkt]);
    }

    #[test]
    fn reassembler_event_dedup_loss_and_sack() {
        let mut r = DataReassembler::default();
        // Event seq 1 repeated 3 times -> delivered once, lost=0
        for rep in 0..3u8 {
            let f = decode_data_frame(&encode_data_frame(
                1,
                u16::from(rep) + 1,
                &[WirePacket {
                    ns_id: 2,
                    kind: PacketKind::Event,
                    priority: Priority::High,
                    compressed: false,
                    is_minipack: false,
                    topic_id: 3,
                    status_meta: rep,
                    corr_id: 1,
                    chunk_idx: 0,
                    chunk_total: 1,
                    payload: b"loot1".to_vec(),
                    msg_crc32: None,
                }],
            ))
            .unwrap();
            let out = r.feed_frame(f, 10.0 + f64::from(rep) * 0.1);
            if rep == 0 {
                assert_eq!(out.len(), 1);
                assert_eq!(out[0].event_lost, 0);
            } else {
                assert!(out.is_empty());
            }
        }
        // Event seq 4 arrives (seq 2 and 3 lost -> event_lost == 2)
        let f4 = decode_data_frame(&encode_data_frame(
            1,
            10,
            &[WirePacket {
                ns_id: 2,
                kind: PacketKind::Event,
                priority: Priority::High,
                compressed: false,
                is_minipack: false,
                topic_id: 3,
                status_meta: 0,
                corr_id: 4,
                chunk_idx: 0,
                chunk_total: 1,
                payload: b"loot4".to_vec(),
                msg_crc32: None,
            }],
        ))
        .unwrap();
        let out4 = r.feed_frame(f4, 11.0);
        assert_eq!(out4.len(), 1);
        assert_eq!(out4[0].event_lost, 2);

        // Large 3-chunk LZ response where chunk 1 is dropped -> SACK reports [1] -> retransmit completes!
        let big = "quest_row_payload_1234567890".repeat(30).into_bytes();
        let comp = lz::compress(&big);
        let msg_crc = crc32_ieee(&comp);
        let c0 = comp[..comp.len() / 3].to_vec();
        let c1 = comp[comp.len() / 3..(2 * comp.len()) / 3].to_vec();
        let c2 = comp[(2 * comp.len()) / 3..].to_vec();

        let make_chunk = |idx: u16, data: Vec<u8>, crc: Option<u32>| WirePacket {
            ns_id: 2,
            kind: PacketKind::Response,
            priority: Priority::Normal,
            compressed: true,
            is_minipack: false,
            topic_id: 5,
            status_meta: 0,
            corr_id: 77,
            chunk_idx: idx,
            chunk_total: 3,
            payload: data,
            msg_crc32: crc,
        };
        assert!(r.feed_packet(make_chunk(0, c0, None), 20.0).is_none());
        assert!(r.feed_packet(make_chunk(2, c2, Some(msg_crc)), 20.1).is_none());
        assert_eq!(r.missing_response_chunks(77), vec![1]);
        let sack_lines = encode_sack_lines(77, &r.missing_response_chunks(77)).unwrap();
        assert!(sack_lines[0].starts_with("/wb9 r 77 1 #"));

        let done = r.feed_packet(make_chunk(1, c1, None), 20.3).expect("completed");
        assert_eq!(done.payload, big);
    }

    #[test]
    fn uplink_formatting_and_multipart() {
        let q = encode_query_line(42, &[("wow.kit", "bag.free", b""), ("wow.kit", "item.count", b"abc")]).unwrap();
        assert!(q.starts_with("/wb9 q 42 wow.kit:bag.free ~;wow.kit:item.count YWJj #"));
        assert_eq!(format_sack_ranges(&[17, 83, 84, 85, 142]), "17,83-85,142");
        let long_payload = vec![b'X'; 300];
        let parts = encode_call_lines(99, "wow.ah", "set_strategy", 0, &long_payload).unwrap();
        assert!(parts.len() >= 2);
        for line in &parts {
            assert!(line.len() <= 250);
            assert!(line.starts_with("/wb9 m 99 "));
        }
        assert_eq!(crc8_smbus(b"123456789"), 0xF4);
    }

    #[test]
    fn fast_frame_u16_tlv_supports_large_slots_over_255_bytes() {
        let slot_a = vec![0xAB; 420];
        let slot_b = vec![0xCD; 600];
        let raw = encode_fast_frame(
            7,
            99,
            &[
                RawFastSlot {
                    ns_id: 1,
                    slot_id: 2,
                    codec: CodecKind::MiniPack,
                    data: slot_a.clone(),
                },
                RawFastSlot {
                    ns_id: 3,
                    slot_id: 4,
                    codec: CodecKind::Raw,
                    data: slot_b.clone(),
                },
            ],
        );
        let dec = decode_fast_frame(&raw).expect("decode u16 FAST frame");
        assert_eq!(dec.layout_gen, 7);
        assert_eq!(dec.fast_seq, 99);
        assert_eq!(dec.slots.len(), 2);
        assert_eq!(dec.slots[0].data, slot_a);
        assert_eq!(dec.slots[1].data, slot_b);
    }
}
