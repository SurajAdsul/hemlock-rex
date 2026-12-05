-- HemLock for Rex. `hemlock rex install` writes this directory and loads it
-- from Rex's init.lua:
--
--   dofile("<dir>/init.lua").setup({ bin = "/path/to/hemlock", dir = "<dir>" })
--
-- The binary owns HemLock's config: `hemlock rex plan --json` lists the
-- enabled features and their keys, and each feature's module registers its
-- actions. Nothing here may break Rex's config load, so every failure is
-- logged and skipped.

local M = {}

local function plan(bin)
  local result, err = rex.exec({ bin, "rex", "plan", "--json" }, { timeout = 5 })
  if result == nil then
    return nil, "couldn't run " .. tostring(bin) .. " (" .. tostring(err) .. ")"
  end
  if not result.ok then
    local why = (result.stderr or ""):gsub("^%s+", ""):gsub("%s+$", "")
    return nil, why ~= "" and why or ("hemlock rex plan exited with " .. tostring(result.code))
  end
  local value, decode_err = rex.json.decode(result.stdout or "")
  if type(value) ~= "table" or type(value.features) ~= "table" then
    return nil, "hemlock rex plan printed something unexpected (" .. tostring(decode_err) .. ")"
  end
  return value
end

function M.setup(opts)
  local ok, err = pcall(function()
    local p, why = plan(opts.bin)
    if p == nil then error(why, 0) end
    for _, feature in ipairs(p.features) do
      local loaded, load_err = pcall(function()
        dofile(opts.dir .. "/" .. feature.id .. ".lua").setup({
          bin = opts.bin,
          actions = feature.actions or {},
        })
      end)
      if not loaded then
        rex.log("error", "hemlock: " .. tostring(feature.id) .. " didn't load: " .. tostring(load_err))
      end
    end
  end)
  if not ok then
    rex.log("error", "hemlock: no features loaded: " .. tostring(err))
  end
end

return M
