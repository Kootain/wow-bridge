-- WowBridge: Binary Framing for Fixed Control Beacon & Dynamic Optical Lanes
-- Wire-exact match with `docs/PROTOCOL.md` Sections 4 & 5.

local _, NS = ...
NS = NS or {}

local CRC = NS.CRC
local strchar = string.char
local strsub = string.sub
local strbyte = string.byte
local tconcat = table.concat
local floor = math.floor
local ceil = math.ceil

local Protocol = {}

Protocol.PROTO_VER = 1

-- Control Beacon constants (fixed 20x4 @ 4-level = 65 data cells = 48 bytes)
Protocol.BEACON_COLS = 20
Protocol.BEACON_ROWS = 4
Protocol.BEACON_PAYLOAD_BYTES = 48
Protocol.BEACON_MAX_LANES = 4

Protocol.CTRL_FLAG_ACTIVE       = 0x80
Protocol.CTRL_FLAG_ERROR        = 0x40
Protocol.CTRL_FLAG_TOGGLE       = 0x20
Protocol.CTRL_FLAG_UPLINK_READY = 0x10
Protocol.CTRL_FLAG_CMD_BOX_OPEN = 0x02
Protocol.CTRL_FLAG_CHAT_OPEN    = 0x01

-- Lane types
Protocol.LANE_FAST    = 0
Protocol.LANE_DATA    = 1
Protocol.LANE_AUX_ROI = 2

-- FAST lane per-slot limits (wire TLV length is u16be = 0..65535; soft perf hint & hard safety cap)
Protocol.FAST_SLOT_WARN_BYTES = 512
Protocol.MAX_FAST_SLOT_BYTES  = 2048

-- Packet kinds (3 bits)
Protocol.KIND_STREAM            = 0
Protocol.KIND_EVENT             = 1
Protocol.KIND_RESPONSE          = 2
Protocol.KIND_PUBLISH           = 3
Protocol.KIND_CTRL              = 4
Protocol.KIND_CALL_STREAM_CHUNK = 5

-- Priority (2 bits)
Protocol.PRIORITY = {
    CRITICAL = 0,
    HIGH     = 1,
    NORMAL   = 2,
    LOW      = 3,
}

-- Packet flags (3 bits inside kind_prio_flags)
Protocol.PKT_FLAG_COMPRESSED    = 0x04
Protocol.PKT_FLAG_MINIPACK      = 0x02
Protocol.PKT_FLAG_HAS_MSG_CRC32 = 0x01

-- Codec kinds for Fast State TLVs
Protocol.CODEC_RAW      = 0
Protocol.CODEC_MINIPACK = 1

-- Response status codes
Protocol.STATUS = {
    OK            = 0,
    NO_HANDLER    = 1,
    UNREADABLE    = 2,
    BAD_PARAMS    = 3,
    BUSY          = 4,
    REJECTED      = 5,
    PENDING_CLICK = 6,
    EXPIRED       = 7,
    FAILED        = 8,
    STREAM_FINAL  = 9,
}

-- System CTRL opcodes (ns_id = 0)
Protocol.CTRL_HEARTBEAT    = 1
Protocol.CTRL_MANIFEST     = 2
Protocol.CTRL_TEST_PATTERN = 3

Protocol.LANE_HEADER_SIZE = 9  -- magic(2) + layout_gen(1) + flags(1) + seq(2) + len(2) + crc8(1)
Protocol.LANE_TRAILER_SIZE = 4 -- crc32(4)
Protocol.LANE_OVERHEAD = 13
Protocol.PKT_HEADER_SIZE = 12

local function u16be(n)
    n = floor(n or 0) % 65536
    return strchar(floor(n / 256), n % 256)
end

local function i16be(n)
    n = floor(n or 0)
    if n < 0 then
        n = 65536 + n
    end
    return u16be(n)
end

local function u32be(n)
    n = floor(n or 0) % 4294967296
    return strchar(
        floor(n / 16777216) % 256,
        floor(n / 65536) % 256,
        floor(n / 256) % 256,
        n % 256
    )
end

Protocol.u16be = u16be
Protocol.i16be = i16be
Protocol.u32be = u32be

Protocol.u16be = u16be
Protocol.i16be = i16be
Protocol.u32be = u32be

--- Encode the 48-byte fixed Control Beacon payload.
function Protocol.EncodeControlBeacon(opts)
    local lanes = opts.lanes or {}
    local laneCount = #lanes
    if laneCount > Protocol.BEACON_MAX_LANES then
        laneCount = Protocol.BEACON_MAX_LANES
    end

    local parts = {
        "WB",
        strchar(Protocol.PROTO_VER, (opts.flags or 0) % 256),
        u16be(opts.epochId or 1),
        u16be(opts.ctrlSeq or 0),
        strchar((opts.layoutGen or 0) % 256, laneCount),
    }

    for i = 1, Protocol.BEACON_MAX_LANES do
        local ld = lanes[i]
        if ld then
            local idType = ((ld.laneId or 0) % 16) * 16 + ((ld.laneType or 0) % 16)
            local levelsCode = (ld.levels == 8) and 1 or 0
            local cellPx = ld.cellPx or 4
            local localCal8 = ld.localCal8 and 2 or 0
            local enc = levelsCode * 64 + (cellPx % 16) * 4 + localCal8
            parts[#parts + 1] = strchar(idType, enc)
                .. i16be(ld.offsetX or 0)
                .. i16be(ld.offsetY or 0)
                .. strchar((ld.cols or 1) % 256, (ld.rows or 1) % 256)
        else
            parts[#parts + 1] = "\0\0\0\0\0\0\0\0"
        end
    end

    parts[#parts + 1] = "\0\0" -- reserved
    local body = tconcat(parts)
    return body .. u32be(CRC.CRC32(body))
end

--- Compute usable raw byte capacity of a dynamic lane grid.
function Protocol.MaxLaneBytes(cols, rows, levels, localCal8)
    local totalCells = cols * rows
    if localCal8 then
        totalCells = totalCells - 8
    end
    local bitsPerCell = (levels == 8) and 9 or 6
    return floor((totalCells * bitsPerCell) / 8)
end

--- Compute max payload bytes inside a DATA lane frame (excluding 13B lane frame overhead).
function Protocol.MaxDataBlockBytes(cols, rows, levels, localCal8)
    local cap = Protocol.MaxLaneBytes(cols, rows, levels, localCal8) - Protocol.LANE_OVERHEAD
    return cap > 0 and cap or 0
end

--- Encode a FAST Lane frame ("WF" + layout_gen + flags + fast_seq + len + crc8 + TLVs + crc32).
--- Each TLV entry uses a 5-byte header: [ns_id:u8][slot_id:u8][codec:u8][len:u16be][data].
function Protocol.EncodeFastFrame(layoutGen, fastSeq, tlvEntries)
    local bodyParts = {}
    local skipped = 0
    for i = 1, #tlvEntries do
        local e = tlvEntries[i]
        local data = e.data or ""
        if #data <= 65535 then
            bodyParts[#bodyParts + 1] = strchar(
                (e.nsId or 0) % 256,
                (e.slotId or 0) % 256,
                (e.codec or 0) % 256
            ) .. u16be(#data) .. data
        else
            skipped = skipped + 1
        end
    end
    local payload = tconcat(bodyParts)
    local hdr8 = "WF"
        .. strchar((layoutGen or 0) % 256, 0)
        .. u16be(fastSeq or 0)
        .. u16be(#payload)
    local frameBody = hdr8 .. strchar(CRC.CRC8(hdr8)) .. payload
    return frameBody .. u32be(CRC.CRC32(frameBody)), skipped
end

--- Encode a single Packet (12B header + payload + optional 4B whole-message CRC32).
function Protocol.EncodePacket(opts)
    local payload = opts.payload or ""
    local kind = (opts.kind or 0) % 8
    local prio = (opts.priority or Protocol.PRIORITY.NORMAL) % 4
    local flags = (opts.flags or 0) % 8
    local hasMsgCrc = (opts.msgCrc32 ~= nil)
    if hasMsgCrc then
        if flags % 2 == 0 then
            flags = flags + Protocol.PKT_FLAG_HAS_MSG_CRC32
        end
    end
    local kpf = kind * 32 + prio * 8 + flags
    local hdr = strchar(
        (opts.nsId or 0) % 256,
        kpf,
        (opts.topicId or 0) % 256,
        (opts.statusMeta or 0) % 256
    )
        .. u16be(opts.corrId or 0)
        .. u16be(opts.chunkIdx or 0)
        .. u16be(opts.chunkTotal or 1)
        .. u16be(#payload)

    if hasMsgCrc then
        return hdr .. payload .. u32be(opts.msgCrc32)
    end
    return hdr .. payload
end

--- Encode a DATA Lane frame ("WD" + layout_gen + flags + pkt_block_seq + pkt_len + crc8 + packets + crc32).
function Protocol.EncodeDataFrame(layoutGen, pktBlockSeq, packedPackets)
    packedPackets = packedPackets or ""
    local hdr8 = "WD"
        .. strchar((layoutGen or 0) % 256, 0)
        .. u16be(pktBlockSeq or 0)
        .. u16be(#packedPackets)
    local frameBody = hdr8 .. strchar(CRC.CRC8(hdr8)) .. packedPackets
    return frameBody .. u32be(CRC.CRC32(frameBody))
end

--- Split a logical payload into chunks of at most `maxChunkPayload` bytes.
function Protocol.SplitChunks(payload, maxChunkPayload)
    payload = payload or ""
    local len = #payload
    if len == 0 then
        return { "" }
    end
    if maxChunkPayload < 1 then
        error("Protocol: maxChunkPayload must be >= 1")
    end
    local total = ceil(len / maxChunkPayload)
    if total > 65535 then
        error("Protocol: message exceeds 65535 chunks")
    end
    local chunks = {}
    for idx = 1, total do
        local s = (idx - 1) * maxChunkPayload + 1
        local e = s + maxChunkPayload - 1
        if e > len then
            e = len
        end
        chunks[idx] = strsub(payload, s, e)
    end
    return chunks
end

--- Convert raw bytes into 0-based quantized RGB level triples (each r,g,b in 0..levels-1).
--- Returns flat tables rOut, gOut, bOut of length `totalCells`.
function Protocol.BytesToLevelTriples(rawBytes, totalCells, levels)
    local len = #rawBytes
    local rOut, gOut, bOut = {}, {}, {}
    local band, bor, lshift, rshift = CRC.band, CRC.bor, CRC.lshift, CRC.rshift

    if levels == 4 then
        local cellPos = 1
        local bytePos = 1
        while cellPos <= totalCells do
            local b0 = (bytePos <= len) and strbyte(rawBytes, bytePos) or 0
            local b1 = (bytePos + 1 <= len) and strbyte(rawBytes, bytePos + 1) or 0
            local b2 = (bytePos + 2 <= len) and strbyte(rawBytes, bytePos + 2) or 0
            bytePos = bytePos + 3

            local c0 = rshift(b0, 2)
            local c1 = bor(lshift(band(b0, 0x03), 4), rshift(b1, 4))
            local c2 = bor(lshift(band(b1, 0x0F), 2), rshift(b2, 6))
            local c3 = band(b2, 0x3F)

            local vals = { c0, c1, c2, c3 }
            for k = 1, 4 do
                if cellPos <= totalCells then
                    local v = vals[k]
                    rOut[cellPos] = band(rshift(v, 4), 3)
                    gOut[cellPos] = band(rshift(v, 2), 3)
                    bOut[cellPos] = band(v, 3)
                    cellPos = cellPos + 1
                end
            end
        end
    else
        local bitBuf = 0
        local bitCount = 0
        local bytePos = 1
        for cellPos = 1, totalCells do
            while bitCount < 9 do
                local b = (bytePos <= len) and strbyte(rawBytes, bytePos) or 0
                bytePos = bytePos + 1
                bitBuf = bor(lshift(bitBuf, 8), b)
                bitCount = bitCount + 8
            end
            bitCount = bitCount - 9
            local v = band(rshift(bitBuf, bitCount), 0x1FF)
            bitBuf = (bitCount > 0) and band(bitBuf, lshift(1, bitCount) - 1) or 0
            rOut[cellPos] = band(rshift(v, 6), 7)
            gOut[cellPos] = band(rshift(v, 3), 7)
            bOut[cellPos] = band(v, 7)
        end
    end
    return rOut, gOut, bOut
end

NS.Protocol = Protocol
return Protocol
