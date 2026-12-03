-- WowBridge: LZ-WB v1 Byte-Oriented LZSS Compressor/Decompressor
-- Wire-exact match with `docs/PROTOCOL.md` Section 3.
-- Window: 4096 bytes | Match len: 3..18 | 2-byte big-endian match token.

local _, NS = ...
NS = NS or {}

local MiniPack = NS.MiniPack
local strbyte = string.byte
local strchar = string.char
local strsub = string.sub
local tconcat = table.concat
local floor = math.floor

local LZ = {}

local MAX_WINDOW = 4096
local MIN_MATCH = 3
local MAX_MATCH = 18
local MAX_DECOMPRESS_BYTES = 16 * 1024 * 1024

--- Compress raw bytes into LZ-WB v1 format.
function LZ.Compress(raw)
    raw = raw or ""
    local len = #raw
    local out = { MiniPack.EncodeUVarint(len) }
    if len == 0 then
        return out[1]
    end

    local head = {} -- 3-byte hash -> latest 1-based position
    local pos = 1

    while pos <= len do
        local ctrl = 0
        local bitVal = 1
        local group = {}
        local gIdx = 1

        for _ = 1, 8 do
            if pos > len then
                break
            end
            local bestLen = 0
            local bestDist = 0

            if pos + MIN_MATCH - 1 <= len then
                local h = strbyte(raw, pos) * 65536 + strbyte(raw, pos + 1) * 256 + strbyte(raw, pos + 2)
                local cand = head[h]
                head[h] = pos
                if cand and (pos - cand) <= MAX_WINDOW and (pos - cand) >= 1 then
                    local maxL = len - pos + 1
                    if maxL > MAX_MATCH then
                        maxL = MAX_MATCH
                    end
                    local m = 0
                    while m < maxL and strbyte(raw, cand + m) == strbyte(raw, pos + m) do
                        m = m + 1
                    end
                    if m >= MIN_MATCH then
                        bestLen = m
                        bestDist = pos - cand
                    end
                end
            end

            if bestLen >= MIN_MATCH then
                ctrl = ctrl + bitVal
                local token = (bestDist - 1) * 16 + (bestLen - MIN_MATCH)
                group[gIdx] = strchar(floor(token / 256), token % 256)
                gIdx = gIdx + 1
                -- Update hash entries for intermediate bytes to improve ratio
                local stopIdx = pos + bestLen - 1
                if stopIdx + 2 > len then
                    stopIdx = len - 2
                end
                for k = pos + 1, stopIdx do
                    local hk = strbyte(raw, k) * 65536 + strbyte(raw, k + 1) * 256 + strbyte(raw, k + 2)
                    head[hk] = k
                end
                pos = pos + bestLen
            else
                group[gIdx] = strsub(raw, pos, pos)
                gIdx = gIdx + 1
                pos = pos + 1
            end
            bitVal = bitVal * 2
        end

        out[#out + 1] = strchar(ctrl) .. tconcat(group)
    end

    return tconcat(out)
end

--- Decompress LZ-WB v1 bytes back to raw string.
function LZ.Decompress(comp)
    local targetLen, pos = MiniPack.DecodeUVarint(comp, 1)
    if targetLen > MAX_DECOMPRESS_BYTES then
        error("LZ: uncompressed_len exceeds 16MiB limit")
    end
    if targetLen == 0 then
        return ""
    end

    local compLen = #comp
    local out = {}
    local outLen = 0

    while outLen < targetLen do
        if pos > compLen then
            error("LZ: unexpected EOF reading ctrl byte")
        end
        local ctrl = strbyte(comp, pos)
        pos = pos + 1

        for _ = 1, 8 do
            if outLen >= targetLen then
                break
            end
            local isMatch = (ctrl % 2) == 1
            ctrl = floor(ctrl / 2)

            if not isMatch then
                if pos > compLen then
                    error("LZ: unexpected EOF reading literal")
                end
                outLen = outLen + 1
                out[outLen] = strsub(comp, pos, pos)
                pos = pos + 1
            else
                if pos + 1 > compLen then
                    error("LZ: unexpected EOF reading match token")
                end
                local hi, lo = strbyte(comp, pos, pos + 1)
                pos = pos + 2
                local token = hi * 256 + lo
                local dist = floor(token / 16) + 1
                local mLen = (token % 16) + MIN_MATCH
                if dist > outLen then
                    error("LZ: invalid match distance")
                end
                if outLen + mLen > targetLen then
                    error("LZ: match overflows targetLen")
                end
                for _ = 1, mLen do
                    local src = out[outLen - dist + 1]
                    outLen = outLen + 1
                    out[outLen] = src
                end
            end
        end
    end

    return tconcat(out)
end

NS.LZ = LZ
return LZ
