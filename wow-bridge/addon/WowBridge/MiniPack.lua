-- WowBridge: MiniPack v1 Codec & RFC 4648 Base64Url (No Padding)
-- Byte-exact match with `docs/PROTOCOL.md` Sections 1.4, 1.5, and 2.

local _, NS = ...
NS = NS or {}

local strbyte = string.byte
local strchar = string.char
local strsub = string.sub
local tconcat = table.concat
local tsort = table.sort
local floor = math.floor
local frexp = math.frexp
local ldexp = math.ldexp
local huge = math.huge

local MiniPack = {}

MiniPack.TAG_NULL    = 0x00
MiniPack.TAG_FALSE   = 0x01
MiniPack.TAG_TRUE    = 0x02
MiniPack.TAG_UINT    = 0x03
MiniPack.TAG_NEGINT  = 0x04
MiniPack.TAG_FLOAT64 = 0x05
MiniPack.TAG_STR     = 0x06
MiniPack.TAG_BYTES   = 0x07
MiniPack.TAG_ARRAY   = 0x08
MiniPack.TAG_MAP     = 0x09

local MAX_SAFE_INT = 9007199254740991 -- 2^53 - 1

--- Wrap a Lua string so MiniPack encodes it as TAG_BYTES (0x07) instead of TAG_STR (0x06).
function MiniPack.Bytes(raw)
    return { __wb_bytes = tostring(raw or "") }
end

--- LEB128 unsigned varint (supports exact 53-bit Lua integers).
function MiniPack.EncodeUVarint(n)
    n = floor(tonumber(n) or 0)
    if n < 0 then
        n = 0
    end
    local parts = {}
    local idx = 1
    while n >= 128 do
        parts[idx] = strchar((n % 128) + 128)
        n = floor(n / 128)
        idx = idx + 1
    end
    parts[idx] = strchar(n)
    return tconcat(parts)
end

function MiniPack.DecodeUVarint(str, pos)
    pos = pos or 1
    local len = #str
    local res = 0
    local mult = 1
    for _ = 1, 9 do
        if pos > len then
            error("MiniPack: truncated uvarint")
        end
        local b = strbyte(str, pos)
        pos = pos + 1
        if b < 128 then
            res = res + b * mult
            return res, pos
        end
        res = res + (b - 128) * mult
        mult = mult * 128
    end
    error("MiniPack: uvarint overflow")
end

-- Pure Lua IEEE-754 binary64 Big-Endian encoder/decoder
local function encodeF64BE(x)
    local sign = 0
    if x < 0 or (x == 0 and 1 / x < 0) then
        sign = 128
        x = -x
    end
    if x ~= x then -- NaN
        return strchar(0x7F, 0xF8, 0, 0, 0, 0, 0, 0)
    end
    if x == huge then
        return strchar(sign + 0x7F, 0xF0, 0, 0, 0, 0, 0, 0)
    end
    if x == 0 then
        return strchar(sign, 0, 0, 0, 0, 0, 0, 0)
    end

    local mant, exp = frexp(x)
    -- Normalize: x = mant * 2^exp, mant in [0.5, 1)
    local biased = exp + 1022
    local m
    if biased <= 0 then
        -- Subnormal
        biased = 0
        m = floor(ldexp(x, 1074) + 0.5)
    else
        m = floor((mant * 2 - 1) * 4503599627370496 + 0.5) -- 2^52
        if m >= 4503599627370496 then
            m = 0
            biased = biased + 1
        end
    end

    local b1 = sign + floor(biased / 16)
    local b2 = (biased % 16) * 16 + floor(m / 281474976710656) -- 2^48
    m = m % 281474976710656
    local b3 = floor(m / 1099511627776) -- 2^40
    m = m % 1099511627776
    local b4 = floor(m / 4294967296) -- 2^32
    m = m % 4294967296
    local b5 = floor(m / 16777216)
    m = m % 16777216
    local b6 = floor(m / 65536)
    m = m % 65536
    local b7 = floor(m / 256)
    local b8 = m % 256
    return strchar(b1, b2, b3, b4, b5, b6, b7, b8)
end

local function decodeF64BE(str, pos)
    if pos + 7 > #str then
        error("MiniPack: truncated float64")
    end
    local b1, b2, b3, b4, b5, b6, b7, b8 = strbyte(str, pos, pos + 7)
    local sign = (b1 >= 128) and -1 or 1
    local exp = (b1 % 128) * 16 + floor(b2 / 16)
    local mant = ((((((b2 % 16) * 256 + b3) * 256 + b4) * 256 + b5) * 256 + b6) * 256 + b7) * 256 + b8
    local val
    if exp == 2047 then
        val = (mant == 0) and (sign * huge) or (0 / 0)
    elseif exp == 0 then
        val = sign * ldexp(mant, -1074)
    else
        val = sign * ldexp(1 + mant / 4503599627370496, exp - 1023)
    end
    return val, pos + 8
end

local function isArray(tbl)
    local count = 0
    for k, _ in pairs(tbl) do
        if type(k) ~= "number" or k < 1 or floor(k) ~= k then
            return false, 0
        end
        count = count + 1
    end
    if count == 0 then
        -- Empty table encodes as empty map unless explicitly marked with __wb_array
        if tbl.__wb_array then
            return true, 0
        end
        return false, 0
    end
    for i = 1, count do
        if tbl[i] == nil then
            return false, 0
        end
    end
    return true, count
end

local function encodeInto(val, out, deterministic)
    local t = type(val)
    if val == nil then
        out[#out + 1] = strchar(MiniPack.TAG_NULL)
    elseif t == "boolean" then
        out[#out + 1] = strchar(val and MiniPack.TAG_TRUE or MiniPack.TAG_FALSE)
    elseif t == "number" then
        if val == val and val ~= huge and val ~= -huge and floor(val) == val
            and val >= -MAX_SAFE_INT and val <= MAX_SAFE_INT then
            if val >= 0 then
                out[#out + 1] = strchar(MiniPack.TAG_UINT) .. MiniPack.EncodeUVarint(val)
            else
                out[#out + 1] = strchar(MiniPack.TAG_NEGINT) .. MiniPack.EncodeUVarint(-val)
            end
        else
            out[#out + 1] = strchar(MiniPack.TAG_FLOAT64) .. encodeF64BE(val)
        end
    elseif t == "string" then
        out[#out + 1] = strchar(MiniPack.TAG_STR) .. MiniPack.EncodeUVarint(#val) .. val
    elseif t == "table" then
        if type(val.__wb_bytes) == "string" then
            local b = val.__wb_bytes
            out[#out + 1] = strchar(MiniPack.TAG_BYTES) .. MiniPack.EncodeUVarint(#b) .. b
            return
        end
        local arr, n = isArray(val)
        if arr then
            out[#out + 1] = strchar(MiniPack.TAG_ARRAY) .. MiniPack.EncodeUVarint(n)
            for i = 1, n do
                encodeInto(val[i], out, deterministic)
            end
        else
            local entries = {}
            for k, v in pairs(val) do
                if k ~= "__wb_array" then
                    local kBuf = {}
                    encodeInto(k, kBuf, deterministic)
                    entries[#entries + 1] = { kBin = tconcat(kBuf), v = v }
                end
            end
            if deterministic and #entries > 1 then
                tsort(entries, function(a, b) return a.kBin < b.kBin end)
            end
            out[#out + 1] = strchar(MiniPack.TAG_MAP) .. MiniPack.EncodeUVarint(#entries)
            for i = 1, #entries do
                out[#out + 1] = entries[i].kBin
                encodeInto(entries[i].v, out, deterministic)
            end
        end
    else
        error("MiniPack: unsupported Lua type: " .. t)
    end
end

function MiniPack.Encode(val, deterministic)
    local out = {}
    encodeInto(val, out, deterministic ~= false)
    return tconcat(out)
end

local function decodeAt(str, pos)
    if pos > #str then
        error("MiniPack: unexpected EOF")
    end
    local tag = strbyte(str, pos)
    pos = pos + 1
    if tag == MiniPack.TAG_NULL then
        return nil, pos
    elseif tag == MiniPack.TAG_FALSE then
        return false, pos
    elseif tag == MiniPack.TAG_TRUE then
        return true, pos
    elseif tag == MiniPack.TAG_UINT then
        return MiniPack.DecodeUVarint(str, pos)
    elseif tag == MiniPack.TAG_NEGINT then
        local mag, nextPos = MiniPack.DecodeUVarint(str, pos)
        return -mag, nextPos
    elseif tag == MiniPack.TAG_FLOAT64 then
        return decodeF64BE(str, pos)
    elseif tag == MiniPack.TAG_STR then
        local n, nextPos = MiniPack.DecodeUVarint(str, pos)
        if nextPos + n - 1 > #str then
            error("MiniPack: truncated string")
        end
        return strsub(str, nextPos, nextPos + n - 1), nextPos + n
    elseif tag == MiniPack.TAG_BYTES then
        local n, nextPos = MiniPack.DecodeUVarint(str, pos)
        if nextPos + n - 1 > #str then
            error("MiniPack: truncated bytes")
        end
        return MiniPack.Bytes(strsub(str, nextPos, nextPos + n - 1)), nextPos + n
    elseif tag == MiniPack.TAG_ARRAY then
        local n, nextPos = MiniPack.DecodeUVarint(str, pos)
        local arr = {}
        pos = nextPos
        for i = 1, n do
            local item
            item, pos = decodeAt(str, pos)
            arr[i] = item
        end
        return arr, pos
    elseif tag == MiniPack.TAG_MAP then
        local n, nextPos = MiniPack.DecodeUVarint(str, pos)
        local map = {}
        pos = nextPos
        for _ = 1, n do
            local k, v
            k, pos = decodeAt(str, pos)
            v, pos = decodeAt(str, pos)
            if k ~= nil then
                map[k] = v
            end
        end
        return map, pos
    else
        error("MiniPack: unknown tag " .. tostring(tag))
    end
end

function MiniPack.Decode(str, pos)
    return decodeAt(str, pos or 1)
end

-- RFC 4648 Section 5 Base64Url (Unpadded)
local B64_ENC = {}
local B64_DEC = {}
local B64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
for i = 1, 64 do
    local ch = strsub(B64_ALPHABET, i, i)
    B64_ENC[i - 1] = ch
    B64_DEC[strbyte(ch, 1)] = i - 1
end

function MiniPack.Base64UrlEncode(raw)
    if not raw or #raw == 0 then
        return ""
    end
    local out = {}
    local idx = 1
    local len = #raw
    local i = 1
    while i <= len do
        local b0 = strbyte(raw, i)
        local b1 = (i + 1 <= len) and strbyte(raw, i + 1) or nil
        local b2 = (i + 2 <= len) and strbyte(raw, i + 2) or nil
        local n0 = floor(b0 / 4)
        local n1 = (b0 % 4) * 16 + floor((b1 or 0) / 16)
        out[idx] = B64_ENC[n0]
        out[idx + 1] = B64_ENC[n1]
        idx = idx + 2
        if b1 ~= nil then
            local n2 = (b1 % 16) * 4 + floor((b2 or 0) / 64)
            out[idx] = B64_ENC[n2]
            idx = idx + 1
            if b2 ~= nil then
                out[idx] = B64_ENC[b2 % 64]
                idx = idx + 1
            end
        end
        i = i + 3
    end
    return tconcat(out)
end

function MiniPack.Base64UrlDecode(b64)
    if not b64 or #b64 == 0 then
        return ""
    end
    local len = #b64
    if len % 4 == 1 then
        return nil, "invalid base64url length"
    end
    local out = {}
    local idx = 1
    local i = 1
    while i <= len do
        local c0 = B64_DEC[strbyte(b64, i)]
        local c1 = B64_DEC[strbyte(b64, i + 1)]
        if c0 == nil or c1 == nil then
            return nil, "invalid base64url char"
        end
        out[idx] = strchar(c0 * 4 + floor(c1 / 16))
        idx = idx + 1
        if i + 2 <= len then
            local c2 = B64_DEC[strbyte(b64, i + 2)]
            if c2 == nil then
                return nil, "invalid base64url char"
            end
            out[idx] = strchar((c1 % 16) * 16 + floor(c2 / 4))
            idx = idx + 1
            if i + 3 <= len then
                local c3 = B64_DEC[strbyte(b64, i + 3)]
                if c3 == nil then
                    return nil, "invalid base64url char"
                end
                out[idx] = strchar((c2 % 4) * 64 + c3)
                idx = idx + 1
            end
        end
        i = i + 4
    end
    return tconcat(out)
end

NS.MiniPack = MiniPack
return MiniPack
