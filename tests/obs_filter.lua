local ffi = require("ffi")
local words = ffi.new("uint64_t[4]")
local now
local function clock() return now end

local filter, handles, views, effects, graphics = nil, 0, 0, 0, false
local weak_refs, refs = 0, 0
local skipped, rendered, params = 0, 0, {}
local on_begin, original_frames = nil, 0
local failure, width, height, rendering = nil, 1920, 1080, false
local kernel = {
    GetTickCount64 = clock,
    CreateFileMappingA = function(file, security, access, high, size, name)
        assert(file == ffi.cast("void *", -1) and not security and access == 4)
        assert(high == 0 and size == 32 and name == "Local\\StreamEffects.OBS.v1")
        if failure == "open" then return nil end
        handles = handles + 1
        if handles == 1 then ffi.fill(words, 32) end
        return handles
    end,
    GetLastError = function() return handles > 1 and 183 or 0 end,
    MapViewOfFile = function(handle, access, high, low, size)
        assert(handle == 1 and access == 2 and high == 0 and low == 0 and size == 32)
        if failure == "map" then return nil end
        views = views + 1
        return words
    end,
    CloseHandle = function(handle)
        assert(handle == handles)
        handles = handles - 1
    end,
    UnmapViewOfFile = function(view)
        assert(view == words and words[0] == 0 and words[3] == 0)
        views = views - 1
    end,
}
local function parameter(key, value) params[key] = value end
function script_path() return "integrations/obs/" end
obslua = {
    OBS_SOURCE_TYPE_FILTER = 1, OBS_SOURCE_VIDEO = 1,
    GS_RGBA = 3, OBS_NO_DIRECT_RENDERING = 0,
    OBS_EFFECT_DEFAULT = 0,
    obs_get_base_effect = function(id) assert(id == 0); return "original" end,
    obs_register_source = function(def) assert(not filter); filter = def end,
    obs_video_info = function() return {} end,
    obs_get_video_info = function(info)
        info.base_width, info.base_height = 2560, 1440
        return true
    end,
    obs_source_get_weak_source = function(source)
        weak_refs = weak_refs + 1
        return source
    end,
    obs_weak_source_get_source = function(source)
        if source.expired then return nil end
        refs = refs + 1
        return source
    end,
    obs_weak_source_release = function() weak_refs = weak_refs - 1 end,
    obs_source_release = function() refs = refs - 1 end,
    obs_source_enabled = function(source) return source.enabled end,
    obs_source_set_enabled = function(source, enabled)
        assert(not source.expired)
        source.enabled = enabled
    end,
    obs_enter_graphics = function()
        assert(not filter, "захват графического контекста при активном типе фильтра")
        assert(not graphics)
        graphics = true
    end,
    obs_leave_graphics = function() assert(graphics); graphics = false end,
    gs_effect_create_from_file = function(path)
        assert(graphics and path == script_path() .. "stream-effects.effect")
        if failure == "shader" then return nil end
        local file = assert(io.open(path))
        local source = file:read("*a")
        file:close()
        effects = effects + 1
        return source
    end,
    gs_effect_get_param_by_name = function(source, name)
        if failure == name then return nil end
        if failure ~= "parameter" and source:find(name .. ";", 1, true) then return name end
    end,
    gs_effect_get_technique = function(source, name)
        if failure ~= name and source:find("technique " .. name, 1, true) then return name end
    end,
    gs_technique_get_pass_by_idx = function(technique, index)
        return technique == "Draw" and index == 0 and failure ~= "pass"
    end,
    gs_effect_destroy = function() assert(graphics); effects = effects - 1 end,
    gs_effect_set_float = parameter, gs_effect_set_bool = parameter,
    obs_filter_get_parent = function(source) return source.parent end,
    obs_filter_get_target = function(source)
        assert(rendering, "заимствованная цель вне video_render")
        return source.target
    end,
    obs_source_get_unversioned_id = function(parent) return parent end,
    obs_source_get_base_width = function(target) assert(target == "input"); return width end,
    obs_source_get_base_height = function(target) assert(target == "input"); return height end,
    obs_source_skip_video_filter = function() skipped = skipped + 1 end,
    obs_source_process_filter_begin = function(_, format, direct)
        assert(format == 3 and direct == 0)
        if on_begin then on_begin() end
        return failure ~= "begin"
    end,
    obs_source_process_filter_end = function(_, effect, w, h)
        assert(w == width and h == height)
        if effect == "original" then
            original_frames = original_frames + 1
        else
            assert(effect:find("technique Draw", 1, true))
            rendered = rendered + 1
        end
    end,
}
local function load_script()
    package.loaded.ffi = setmetatable({os = "Windows", arch = "x64", C = kernel}, {__index = ffi})
    local receive = dofile(script_path() .. "stream-effects.lua")
    package.loaded.ffi = ffi
    return receive
end
local receive = load_script()

local function frame(state, time, command, heartbeat, expected)
    now, words[1], words[2] = time, command, heartbeat
    assert(receive(state, words, clock) == expected, "кадр " .. time .. ", команда " .. tostring(command))
end

for _, invalid in ipairs({
    {1000, 0, 0}, {1000, 1, 1}, {1000, 4000, 1000}, {1000, 4003, 1000},
    {1000, 4005, 1001}, {1000, 4001, 999}, {1000, 4001, 1001},
    {1251, 4001, 1251}, {1000, 0xffffffffffffffffULL, 1000},
}) do
    frame({}, unpack(invalid))
end

for mode = 1, 2 do
    local state, command = {}, 4000 + mode
    frame(state, 1250, command, 1200, mode)
    frame(state, 1699, command, 1200, mode)
    frame(state, 1700, command, 1200, nil)
    frame(state, 1701, command, 1700, nil)
    frame(state, 2000, 8000 + mode, 2000, mode)
    frame(state, 11999, 8000 + mode, 11950, mode)
    frame(state, 12000, 8000 + mode, 12000, nil)
end

local state = {}
frame(state, 1000, 4001, 1000, 1)
frame(state, 1010, 0, 1000, nil)
frame(state, 1020, 4001, 1020, nil)
frame(state, 1030, 4002, 1030, nil)
frame(state, 1040, 4162, 1040, 2)
frame(state, 1060, 4001, 1060, nil)

-- Между чтениями команды отправитель успел снять показ.
local torn = setmetatable({}, {__index = function(t, index)
    if index == 2 then t[1] = 0; return 1000 end
    return 4001
end})
now = 1000
assert(receive({}, torn, clock) == nil)
print("OBS: сигнал, остановка, повтор и сроки — OK")

assert(filter and filter.type == 1 and filter.output_flags == 1 and filter.get_name() == "Stream Effects")
local function create(parent)
    local source = {parent = parent, target = "input", enabled = true}
    local data = filter.create({}, source)
    assert(not graphics)
    if filter.video_tick then filter.video_tick(data, 0.016) end
    assert(filter.get_width(data) > 0 and filter.get_height(data) > 0, "пропуск первого кадра")
    return data, source
end
local function render(data)
    rendering = true
    filter.video_render(data)
    rendering = false
    assert(filter.get_width(data) > 0 and filter.get_height(data) > 0)
    if width > 0 and height > 0 then
        assert(filter.get_width(data) == width and filter.get_height(data) == height)
    end
end
local function bypass(data)
    local before, count = skipped, rendered
    render(data)
    assert(skipped == before + 1 and rendered == count)
end
local function unload_script()
    filter = nil -- OBS снимает регистрацию перед script_unload.
    script_unload()
    assert(not graphics and handles == 0 and views == 0 and effects == 0)
    assert(weak_refs == 0 and refs == 0)
end

local first, retained = create("game_capture")
local duplicate, removed = create("game_capture")
removed.expired = true
filter.destroy(duplicate)
assert(effects == 1 and retained.enabled)
filter.destroy(first)
unload_script()
assert(not retained.enabled, "в сцене остался включённый фильтр без обработчика")
for _, fault in ipairs({"shader", "parameter", "Draw", "pass", "image", "open", "map", "source"}) do
    failure = fault
    load_script()
    local data = create(fault == "source" and "camera" or "game_capture")
    bypass(data)
    assert(handles == 0 and views == 0, "фильтр объявил готовность при отказе " .. fault)
    if fault == "open" or fault == "map" then
        failure, now = nil, now + 1000
        bypass(data)
        assert(handles == 1 and views == 1 and words[0] == now, "нет восстановления после " .. fault)
    end
    filter.destroy(data)
    unload_script()
end

failure, now = nil, 2000
load_script()
local game = create("game_capture")
width, height = 0, 0
bypass(game)
assert(handles == 0)
width, height = 1920, 1080
bypass(game)
assert(words[0] == now and words[3] == 0)
words[1], words[2] = 8001, now
render(game)
assert(rendered == 1 and params.marker == false and words[3] == 8001)
local second = create("game_capture")
bypass(second)
filter.destroy(second)
assert(handles == 1 and views == 1 and words[3] == 8001)
now = 2500
bypass(game)
assert(words[3] == 0)
width, height = 1280, 720
words[1], words[2] = 10002, now
render(game)
assert(rendered == 2 and params.marker == true and words[3] == 10002)
assert(params.frame_width == width and params.frame_height == height)
words[1] = 0
bypass(game)
assert(words[3] == 0)
failure, now, words[1], words[2] = "begin", 3000, 12001, 3000
render(game)
assert(rendered == 2 and words[3] == 0 and words[0] == 0)
failure = nil
bypass(game)
local remaining = create("game_capture")
bypass(remaining)
filter.destroy(game)
now = 4000
bypass(remaining)
assert(words[0] == now and words[1] == 0 and words[3] == 0, "канал остался занят после удаления владельца")
words[1], words[2] = 16001, now
render(remaining)
assert(rendered == 3 and words[3] == 16001)
filter.destroy(remaining)

-- Захват текстуры может завершиться уже после отзыва, паузы или смены команды.
for _, case in ipairs({
    {"стоп", 1010, 1000, 1011, 0},
    {"другой запуск", 1010, 1000, 1011, 4041},
    {"первый кадр", 1250, 1200, 1251, 4001},
    {"потеря активности", 1499, 1000, 1500, 4001},
    {"истечение срока", 10999, 10950, 11000, 4001},
}) do
    local name, before, heartbeat, after, command = unpack(case)
    local trial = create("game_capture")
    now = 1000
    bypass(trial)
    words[1], words[2] = 4001, now
    if before > 1250 then render(trial) end
    now, words[2] = before, heartbeat
    on_begin = function() now, words[1], words[2] = after, command, command == 4041 and 1011 or heartbeat end
    local blurred, clean = rendered, original_frames
    render(trial)
    on_begin = nil
    assert(rendered == blurred and original_frames == clean + 1 and words[3] == 0, name)
    if command == 4041 then
        render(trial)
        assert(words[3] == 4041)
    else
        bypass(trial)
    end
    filter.destroy(trial)
end
unload_script()
print("OBS: регистрация, кадры, отказы и освобождение ресурсов — OK")
