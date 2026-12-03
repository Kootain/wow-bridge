use std::collections::HashMap;

use wb_proto::minipack::{self, MpValue};
use wb_types::proto::{
    CodecKind, ManifestApp, ManifestGlyphBox, ManifestSnapshot, ManifestTopic, StreamMode,
};
use wb_types::{WbError, WbResult};

/// Runtime symbol table built from `CTRL_MANIFEST` packets sent by `addon/WowBridge`.
#[derive(Debug, Default)]
pub struct ManifestRegistry {
    snapshot: ManifestSnapshot,
    ns_by_id: HashMap<u8, String>,
    id_by_ns: HashMap<String, u8>,
    states: HashMap<(u8, u8), ManifestTopic>,
    events: HashMap<(u8, u8), ManifestTopic>,
    streams: HashMap<(u8, u8), ManifestTopic>,
    queries: HashMap<(u8, u8), ManifestTopic>,
    calls: HashMap<(u8, u8), ManifestTopic>,
}

impl ManifestRegistry {
    pub fn snapshot(&self) -> &ManifestSnapshot {
        &self.snapshot
    }

    pub fn clear(&mut self) {
        self.snapshot = ManifestSnapshot::default();
        self.ns_by_id.clear();
        self.id_by_ns.clear();
        self.states.clear();
        self.events.clear();
        self.streams.clear();
        self.queries.clear();
        self.calls.clear();
    }

    /// Decode a `CTRL_MANIFEST` MiniPack payload and apply it if newer or different.
    /// Returns `Ok(Some(snapshot))` when the manifest changed.
    pub fn apply_wire_payload(&mut self, raw: &[u8]) -> WbResult<Option<ManifestSnapshot>> {
        let parsed = decode_manifest_minipack(raw)?;
        if parsed == self.snapshot {
            return Ok(None);
        }
        self.apply_snapshot(parsed.clone());
        Ok(Some(parsed))
    }

    pub fn apply_snapshot(&mut self, snap: ManifestSnapshot) {
        self.clear();
        for app in &snap.apps {
            self.ns_by_id.insert(app.id, app.ns.clone());
            self.id_by_ns.insert(app.ns.clone(), app.id);
            for t in &app.states {
                self.states.insert((app.id, t.id), t.clone());
            }
            for t in &app.events {
                self.events.insert((app.id, t.id), t.clone());
            }
            for t in &app.streams {
                self.streams.insert((app.id, t.id), t.clone());
            }
            for t in &app.queries {
                self.queries.insert((app.id, t.id), t.clone());
            }
            for t in &app.calls {
                self.calls.insert((app.id, t.id), t.clone());
            }
        }
        self.snapshot = snap;
    }

    pub fn ns_name(&self, ns_id: u8) -> String {
        self.ns_by_id
            .get(&ns_id)
            .cloned()
            .unwrap_or_else(|| format!("ns#{ns_id}"))
    }

    pub fn state_name(&self, ns_id: u8, slot_id: u8) -> String {
        self.states
            .get(&(ns_id, slot_id))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("slot#{slot_id}"))
    }

    pub fn event_name(&self, ns_id: u8, topic_id: u8) -> String {
        self.events
            .get(&(ns_id, topic_id))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("event#{topic_id}"))
    }

    pub fn stream_name(&self, ns_id: u8, topic_id: u8) -> String {
        self.streams
            .get(&(ns_id, topic_id))
            .map(|t| t.name.clone())
            .unwrap_or_else(|| format!("stream#{topic_id}"))
    }

    pub fn query_name(&self, ns_id: u8, topic_id: u8) -> Option<String> {
        self.queries.get(&(ns_id, topic_id)).map(|t| t.name.clone())
    }
}

fn parse_codec(s: Option<&str>) -> CodecKind {
    match s {
        Some("raw") => CodecKind::Raw,
        _ => CodecKind::MiniPack,
    }
}

fn parse_mode(s: Option<&str>) -> Option<StreamMode> {
    match s {
        Some("latest") => Some(StreamMode::Latest),
        Some("ordered") => Some(StreamMode::Ordered),
        _ => None,
    }
}

fn parse_topic_list(val: Option<&MpValue>, include_mode: bool) -> Vec<ManifestTopic> {
    let Some(MpValue::Array(items)) = val else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        if let MpValue::Array(cols) = entry {
            let Some(id) = cols.first().and_then(MpValue::as_u64).map(|v| v as u8) else {
                continue;
            };
            let Some(name) = cols.get(1).and_then(MpValue::as_str) else {
                continue;
            };
            let (mode, codec) = if include_mode {
                (
                    parse_mode(cols.get(2).and_then(MpValue::as_str)),
                    parse_codec(cols.get(3).and_then(MpValue::as_str)),
                )
            } else {
                (None, parse_codec(cols.get(2).and_then(MpValue::as_str)))
            };
            out.push(ManifestTopic {
                id,
                name: name.to_string(),
                codec,
                mode,
            });
        }
    }
    out
}

/// Decode the MiniPack map encoded by `buildManifestPayload()` in `addon/WowBridge/Core.lua`.
pub fn decode_manifest_minipack(raw: &[u8]) -> WbResult<ManifestSnapshot> {
    let root = minipack::decode(raw)?;
    let epoch_id = root
        .map_get("epoch")
        .and_then(MpValue::as_u64)
        .unwrap_or(0) as u16;
    let manifest_ver = root
        .map_get("manifest_ver")
        .and_then(MpValue::as_u64)
        .unwrap_or(0) as u16;

    let mut apps = Vec::new();
    if let Some(MpValue::Array(app_vals)) = root.map_get("apps") {
        for app_val in app_vals {
            let Some(id) = app_val
                .map_get("id")
                .and_then(MpValue::as_u64)
                .map(|v| v as u8)
            else {
                continue;
            };
            let Some(ns) = app_val.map_get("ns").and_then(MpValue::as_str) else {
                continue;
            };
            let version = app_val
                .map_get("version")
                .and_then(MpValue::as_u64)
                .unwrap_or(1) as u16;

            apps.push(ManifestApp {
                id,
                ns: ns.to_string(),
                version,
                states: parse_topic_list(app_val.map_get("states"), false),
                events: parse_topic_list(app_val.map_get("events"), false),
                streams: parse_topic_list(app_val.map_get("streams"), true),
                queries: parse_topic_list(app_val.map_get("queries"), false),
                calls: parse_topic_list(app_val.map_get("calls"), false),
            });
        }
    } else if !matches!(root, MpValue::Map(_)) {
        return Err(WbError::Protocol("manifest payload must be a MiniPack map".into()));
    }

    let mut glyph_boxes = Vec::new();
    if let Some(MpValue::Array(box_vals)) = root.map_get("glyph_boxes") {
        for bv in box_vals {
            let Some(key) = bv.map_get("k").and_then(MpValue::as_str) else {
                continue;
            };
            let mod_ids = match bv.map_get("m") {
                Some(MpValue::Array(arr)) => arr
                    .iter()
                    .filter_map(MpValue::as_str)
                    .map(ToOwned::to_owned)
                    .collect(),
                _ => vec![key.to_string()],
            };
            let x = bv.map_get("x").and_then(MpValue::as_u64).unwrap_or(0) as u16;
            let y = bv.map_get("y").and_then(MpValue::as_u64).unwrap_or(0) as u16;
            let w = bv.map_get("w").and_then(MpValue::as_u64).unwrap_or(0) as u16;
            let h = bv.map_get("h").and_then(MpValue::as_u64).unwrap_or(0) as u16;
            let field_count = bv.map_get("f").and_then(MpValue::as_u64).unwrap_or(0) as u8;
            let max_rows = bv.map_get("r").and_then(MpValue::as_u64).unwrap_or(0) as u16;
            glyph_boxes.push(ManifestGlyphBox {
                key: key.to_string(),
                mod_ids,
                x,
                y,
                w,
                h,
                field_count,
                max_rows,
            });
        }
    }

    Ok(ManifestSnapshot {
        epoch_id,
        manifest_ver,
        apps,
        glyph_boxes,
    })
}

/// Helper for encoding a `ManifestSnapshot` into the exact MiniPack wire representation
/// (used by synthetic simulation & tests).
pub fn encode_manifest_minipack(snap: &ManifestSnapshot) -> Vec<u8> {
    let encode_topics = |topics: &[ManifestTopic], include_mode: bool| -> MpValue {
        let arr = topics
            .iter()
            .map(|t| {
                let codec_s = match t.codec {
                    CodecKind::Raw => "raw",
                    CodecKind::MiniPack => "minipack",
                };
                if include_mode {
                    let mode_s = match t.mode.unwrap_or(StreamMode::Ordered) {
                        StreamMode::Ordered => "ordered",
                        StreamMode::Latest => "latest",
                    };
                    MpValue::Array(vec![
                        MpValue::UInt(u64::from(t.id)),
                        MpValue::Str(t.name.clone()),
                        MpValue::Str(mode_s.into()),
                        MpValue::Str(codec_s.into()),
                    ])
                } else {
                    MpValue::Array(vec![
                        MpValue::UInt(u64::from(t.id)),
                        MpValue::Str(t.name.clone()),
                        MpValue::Str(codec_s.into()),
                    ])
                }
            })
            .collect();
        MpValue::Array(arr)
    };

    let apps_val = MpValue::Array(
        snap.apps
            .iter()
            .map(|a| {
                MpValue::Map(vec![
                    (MpValue::Str("id".into()), MpValue::UInt(u64::from(a.id))),
                    (MpValue::Str("ns".into()), MpValue::Str(a.ns.clone())),
                    (
                        MpValue::Str("version".into()),
                        MpValue::UInt(u64::from(a.version)),
                    ),
                    (
                        MpValue::Str("states".into()),
                        encode_topics(&a.states, false),
                    ),
                    (
                        MpValue::Str("events".into()),
                        encode_topics(&a.events, false),
                    ),
                    (
                        MpValue::Str("streams".into()),
                        encode_topics(&a.streams, true),
                    ),
                    (
                        MpValue::Str("queries".into()),
                        encode_topics(&a.queries, false),
                    ),
                    (MpValue::Str("calls".into()), encode_topics(&a.calls, false)),
                ])
            })
            .collect(),
    );

    let root = MpValue::Map(vec![
        (
            MpValue::Str("epoch".into()),
            MpValue::UInt(u64::from(snap.epoch_id)),
        ),
        (
            MpValue::Str("manifest_ver".into()),
            MpValue::UInt(u64::from(snap.manifest_ver)),
        ),
        (MpValue::Str("apps".into()), apps_val),
    ]);
    minipack::encode(&root, true)
}
