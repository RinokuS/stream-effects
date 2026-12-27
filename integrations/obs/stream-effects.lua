-- Сигнал v1: готовность, команда, активность отправителя и подтверждение.
local function current(words, clock, previous)
    local command = tonumber(words[1])
    local heartbeat = tonumber(words[2])
    if command == 0 or command ~= tonumber(words[1]) then return end

    local now = clock()
    local mode = command % 4
    local start = math.floor(command / 4)
    if (mode ~= 1 and mode ~= 2) or start == 0 or start > heartbeat or heartbeat > now
        or now - start >= 10000 or now - heartbeat >= 500
        or (command ~= previous and now - start > 250) then return end
    return command, start, mode
end

-- Чтения общей памяти нельзя объединять, даже если локальных записей между ними нет.
jit.off(current)

local function receive(state, words, clock)
    local previous = state.command
    local command, start, mode = current(words, clock, previous)
    state.command = nil
    if not command then return end
    if command ~= previous then
        if start <= (state.latest or 0) then return end
        state.latest = start
    end
    state.command = command
    return mode
end

local ffi = require("ffi")
if ffi.os ~= "Windows" or ffi.arch ~= "x64" then return false end

ffi.cdef[[
    void *CreateFileMappingA(void *, void *, uint32_t, uint32_t, uint32_t, const char *);
    void *MapViewOfFile(void *, uint32_t, uint32_t, uint32_t, size_t);
    int UnmapViewOfFile(const void *);
    int CloseHandle(void *);
    uint32_t GetLastError(void);
    uint64_t GetTickCount64(void);
]]

local win = ffi.C
local obs = obslua
local filter = {
    id = "stream_effects_v1",
    type = obs.OBS_SOURCE_TYPE_FILTER,
    output_flags = obs.OBS_SOURCE_VIDEO,
    get_name = function() return "Stream Effects" end,
}

local function clock()
    return tonumber(win.GetTickCount64())
end

local function connect(data)
    -- Разрешаем адрес GetLastError до создания, чтобы не потерять код ошибки.
    local last_error = win.GetLastError
    local handle = win.CreateFileMappingA(ffi.cast("void *", -1), nil, 4, 0, 32, "Local\\StreamEffects.OBS.v1")
    if handle == nil then return end
    if last_error() == 183 then -- ERROR_ALREADY_EXISTS: у другого фильтра уже есть канал.
        win.CloseHandle(handle)
        return
    end
    local view = win.MapViewOfFile(handle, 2, 0, 0, 32)
    if view == nil then
        win.CloseHandle(handle)
        return
    end
    data.handle, data.view = handle, view
    data.words = ffi.cast("volatile uint64_t *", view)
end

-- Сцена может пропустить первый video_render при нулевом размере фильтра.
local canvas = obs.obs_video_info()
if not obs.obs_get_video_info(canvas) then return false end

-- В create/destroy OBS уже держит блокировку типа. Поток отрисовки берёт её
-- после графического контекста, поэтому работаем с ним только вне регистрации.
obs.obs_enter_graphics()
local effect = obs.gs_effect_create_from_file(script_path() .. "stream-effects.effect", nil)
local width_param, height_param, marker
if effect then
    width_param = obs.gs_effect_get_param_by_name(effect, "frame_width")
    height_param = obs.gs_effect_get_param_by_name(effect, "frame_height")
    marker = obs.gs_effect_get_param_by_name(effect, "marker")
    local draw = obs.gs_effect_get_technique(effect, "Draw")
    if not (width_param and height_param and marker and obs.gs_effect_get_param_by_name(effect, "image")
            and draw and obs.gs_technique_get_pass_by_idx(draw, 0)) then
        obs.gs_effect_destroy(effect)
        effect = nil
    end
end
obs.obs_leave_graphics()

function script_unload()
    if not effect then return end
    obs.obs_enter_graphics()
    obs.gs_effect_destroy(effect)
    obs.obs_leave_graphics()
end

function filter.create(_, source)
    return {
        source = source, weak = obs.obs_source_get_weak_source(source),
        width = canvas.base_width, height = canvas.base_height,
    }
end

function filter.hide(data)
    data.command = nil
    if data.words then
        data.words[0], data.words[3] = 0, 0
    end
end

function filter.destroy(data)
    filter.hide(data)
    if data.view then
        win.UnmapViewOfFile(data.view)
        win.CloseHandle(data.handle)
    end
    -- При выгрузке скрипта OBS оставляет фильтр в сцене уже без video_render.
    local source = obs.obs_weak_source_get_source(data.weak)
    obs.obs_weak_source_release(data.weak)
    if source then
        if obs.obs_source_enabled(source) then obs.obs_source_set_enabled(source, false) end
        obs.obs_source_release(source)
    end
end

function filter.get_width(data) return data.width end
function filter.get_height(data) return data.height end

function filter.video_render(data)
    local source = data.source
    local parent = obs.obs_filter_get_parent(source)
    local target = obs.obs_filter_get_target(source)
    if not parent or not target then
        filter.hide(data)
        return
    end
    -- Ссылка на цель гарантирована только на время отрисовки. Храним лишь размеры.
    local width, height = obs.obs_source_get_base_width(target), obs.obs_source_get_base_height(target)
    if width > 0 and height > 0 then data.width, data.height = width, height end
    if not effect or width == 0 or height == 0 or obs.obs_source_get_unversioned_id(parent) ~= "game_capture" then
        filter.hide(data)
        return obs.obs_source_skip_video_filter(source)
    end
    local now = clock()
    if not data.words and now >= (data.retry_at or 0) then
        data.retry_at = now + 250
        connect(data)
    end
    local words = data.words
    if not words then return obs.obs_source_skip_video_filter(source) end

    words[0] = now
    local previous = data.command
    local mode = receive(data, words, clock)
    if not mode then
        words[3] = 0
        return obs.obs_source_skip_video_filter(source)
    end
    if not obs.obs_source_process_filter_begin(source, obs.GS_RGBA, obs.OBS_NO_DIRECT_RENDERING) then
        filter.hide(data)
        return
    end
    obs.gs_effect_set_float(width_param, width)
    obs.gs_effect_set_float(height_param, height)
    obs.gs_effect_set_bool(marker, mode == 2)
    -- После begin завершаем уже полученную текстуру даже при отмене.
    if current(words, clock, previous) ~= data.command then
        data.command, words[3] = nil, 0
        return obs.obs_source_process_filter_end(source, obs.obs_get_base_effect(obs.OBS_EFFECT_DEFAULT), width, height)
    end
    obs.obs_source_process_filter_end(source, effect, width, height)
    words[3] = data.command
end

obs.obs_register_source(filter)
return receive
