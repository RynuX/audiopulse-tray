--[[
AudioPulse Tray : module d'interface pour VLC 3.

Écrit toutes les ~2 s, dans %APPDATA%\AudioPulseTray\vlc-now.json, l'état
de lecture, les flux du média (comme l'interface web) et la piste audio
réellement choisie. Rien ne passe par le réseau.

Installé et désinstallé par AudioPulse Tray (clic droit › Module VLC), qui
ajoute « luaintf » à extraintf et règle lua-intf=audiopulse dans vlcrc.
]]

local dir = (os.getenv("APPDATA") or ".") .. "\\AudioPulseTray"
local path = dir .. "\\vlc-now.json"
local tmp = path .. ".tmp"

local function str(s)
    s = tostring(s or "")
    s = s:gsub('[%c"\\]', function(c)
        if c == '"' then
            return '\\"'
        elseif c == "\\" then
            return "\\\\"
        else
            return string.format("\\u%04x", c:byte())
        end
    end)
    return '"' .. s .. '"'
end

local function obj(t)
    local parts = {}
    for k, v in pairs(t) do
        if type(v) == "table" then
            parts[#parts + 1] = str(k) .. ":" .. obj(v)
        else
            parts[#parts + 1] = str(k) .. ":" .. str(v)
        end
    end
    return "{" .. table.concat(parts, ",") .. "}"
end

local function snapshot()
    local input = vlc.object.input()
    if not input then
        return '{"state":"stopped"}'
    end
    local state = vlc.playlist.status() or "stopped"
    local out = { '"state":' .. str(state) }

    -- Piste audio choisie : position parmi les pistes audio (hors « Désactiver »).
    -- Protégé à part : si l'API diffère, le reste est quand même écrit.
    local cur, index, label = nil, -1, ""
    local labels = {}
    pcall(function()
        cur = vlc.var.get(input, "audio-es")
        local vals, texts = vlc.var.get_list(input, "audio-es")
        if type(vals) ~= "table" then
            return
        end
        local k = 0
        for i, v in ipairs(vals) do
            if type(v) == "number" and v >= 0 then
                labels[#labels + 1] = str((type(texts) == "table" and texts[i]) or "")
                if v == cur then
                    index = k
                    label = (type(texts) == "table" and texts[i]) or ""
                end
                k = k + 1
            end
        end
    end)
    out[#out + 1] = '"audio_es":' .. (tonumber(cur) and tostring(cur) or "null")
    out[#out + 1] = '"selected_index":' .. tostring(index)
    out[#out + 1] = '"selected_label":' .. str(label)
    out[#out + 1] = '"labels":[' .. table.concat(labels, ",") .. "]"

    local item = vlc.input.item()
    if item then
        local info = item:info() or {}
        local meta = item:metas() or {}
        info["meta"] = { title = meta["title"], filename = meta["filename"] }
        out[#out + 1] = '"uri":' .. str(item:uri() or "")
        out[#out + 1] = '"information":{"category":' .. obj(info) .. "}"
    end
    return "{" .. table.concat(out, ",") .. "}"
end

local function write(s)
    local f = io.open(tmp, "w")
    if not f then
        return
    end
    f:write(s)
    f:close()
    os.remove(path)
    os.rename(tmp, path)
end

-- VLC 3 n'a pas de vlc.misc.should_die() : à la fermeture, mwait lève
-- l'erreur « Interrupted. », qu'on attrape pour sortir proprement.
local last, last_write = nil, 0
write('{"state":"starting"}')
while true do
    local ok, s = pcall(snapshot)
    if not ok then
        -- Erreur du script : on la publie pour qu'AudioPulse l'affiche.
        s = '{"state":"error","error":' .. str(s) .. "}"
    end
    local now = os.time()
    if s ~= last or now - last_write >= 2 then
        write(s)
        last, last_write = s, now
    end
    if not pcall(vlc.misc.mwait, vlc.misc.mdate() + 500000) then
        break
    end
end
os.remove(path)
