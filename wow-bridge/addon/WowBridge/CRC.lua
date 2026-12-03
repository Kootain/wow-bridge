-- WowBridge: Checksums (CRC8-SMBUS, CRC16-CCITT-FALSE, IEEE CRC32) & Bit Helpers
-- Pure Lua 5.1 compatible (works in Retail/Classic/Forever WoW & offline LuaJIT/Lua 5.4).

local _, NS = ...
NS = NS or {}

local strbyte = string.byte
local strformat = string.format
local floor = math.floor

-- Unified 32-bit bitwise helpers with pure-Lua fallback
local bitlib = _G.bit or _G.bit32
local band, bor, bxor, lshift, rshift

if bitlib then
    band = function(a, b)
        local r = bitlib.band(a, b)
        return r < 0 and (r + 4294967296) or r
    end
    bor = function(a, b)
        local r = bitlib.bor(a, b)
        return r < 0 and (r + 4294967296) or r
    end
    bxor = function(a, b)
        local r = bitlib.bxor(a, b)
        return r < 0 and (r + 4294967296) or r
    end
    lshift = function(a, n)
        local r = bitlib.lshift(a, n)
        return r < 0 and (r + 4294967296) or r
    end
    rshift = function(a, n)
        local r = bitlib.rshift(a, n)
        return r < 0 and (r + 4294967296) or r
    end
else
    -- Pure Lua arithmetic fallback (supports Lua 5.1..5.4 without bit/bit32)
    band = function(a, b)
        a = floor(a) % 4294967296
        b = floor(b) % 4294967296
        local res, p = 0, 1
        while a > 0 and b > 0 do
            local ra, rb = a % 2, b % 2
            if ra == 1 and rb == 1 then
                res = res + p
            end
            a = (a - ra) / 2
            b = (b - rb) / 2
            p = p * 2
        end
        return res
    end
    bor = function(a, b)
        a = floor(a) % 4294967296
        b = floor(b) % 4294967296
        local res, p = 0, 1
        while a > 0 or b > 0 do
            local ra, rb = a % 2, b % 2
            if ra == 1 or rb == 1 then
                res = res + p
            end
            a = (a - ra) / 2
            b = (b - rb) / 2
            p = p * 2
        end
        return res
    end
    bxor = function(a, b)
        a = floor(a) % 4294967296
        b = floor(b) % 4294967296
        local res, p = 0, 1
        while a > 0 or b > 0 do
            local ra, rb = a % 2, b % 2
            if ra ~= rb then
                res = res + p
            end
            a = (a - ra) / 2
            b = (b - rb) / 2
            p = p * 2
        end
        return res
    end
    lshift = function(a, n)
        return (floor(a) * (2 ^ n)) % 4294967296
    end
    rshift = function(a, n)
        return floor((floor(a) % 4294967296) / (2 ^ n))
    end
end

local CRC = {
    band = band,
    bor = bor,
    bxor = bxor,
    lshift = lshift,
    rshift = rshift,
}

-- CRC8-SMBUS (poly 0x07, init 0x00)
local CRC8_TABLE = {}
for i = 0, 255 do
    local c = i
    for _ = 1, 8 do
        if band(c, 0x80) ~= 0 then
            c = band(bxor(lshift(c, 1), 0x07), 0xFF)
        else
            c = band(lshift(c, 1), 0xFF)
        end
    end
    CRC8_TABLE[i] = c
end

function CRC.CRC8(data)
    local crc = 0
    for i = 1, #data do
        crc = CRC8_TABLE[bxor(crc, strbyte(data, i))]
    end
    return crc
end

-- CRC16-CCITT-FALSE (poly 0x1021, init 0xFFFF)
local CRC16_TABLE = {}
for i = 0, 255 do
    local c = lshift(i, 8)
    for _ = 1, 8 do
        if band(c, 0x8000) ~= 0 then
            c = band(bxor(lshift(c, 1), 0x1021), 0xFFFF)
        else
            c = band(lshift(c, 1), 0xFFFF)
        end
    end
    CRC16_TABLE[i] = c
end

function CRC.CRC16(data)
    local crc = 0xFFFF
    for i = 1, #data do
        local idx = band(bxor(rshift(crc, 8), strbyte(data, i)), 0xFF)
        crc = band(bxor(lshift(crc, 8), CRC16_TABLE[idx]), 0xFFFF)
    end
    return crc
end

function CRC.CRC16Hex(data)
    return strformat("%04x", CRC.CRC16(data))
end

-- IEEE CRC32 (reflected poly 0xEDB88320, init 0xFFFFFFFF, xorout 0xFFFFFFFF)
local CRC32_TABLE = {}
for i = 0, 255 do
    local c = i
    for _ = 1, 8 do
        if band(c, 1) ~= 0 then
            c = bxor(rshift(c, 1), 0xEDB88320)
        else
            c = rshift(c, 1)
        end
    end
    CRC32_TABLE[i] = c
end

function CRC.CRC32(data)
    local crc = 0xFFFFFFFF
    for i = 1, #data do
        local idx = band(bxor(crc, strbyte(data, i)), 0xFF)
        crc = bxor(rshift(crc, 8), CRC32_TABLE[idx])
    end
    return bxor(crc, 0xFFFFFFFF)
end

NS.CRC = CRC
return CRC
