-- HemLock prompts: a floating prompt library that pastes into the pane you
-- were in. The binary does the work; this file only opens and closes it.

local M = {}

local SHELL = "com.superlogical.terminal.shell"
local LABEL = "hemlock:prompts"
local BOUNDS = { 0.2, 0.15, 0.6, 0.65 }

local function require_local_pane(ctx)
  if ctx.server ~= nil then
    error("HemLock prompts work in local sessions only (for now).", 0)
  end
  if ctx.session_id == nil or ctx.block_id == nil then
    error("HemLock prompts paste into a pane: focus a terminal pane and try again.", 0)
  end
end

-- The open picker's block in this session, if there is one.
local function find_popup(session_id)
  local listed = rex.session.list_blocks{ session_id = session_id }
  if type(listed) ~= "table" or type(listed.blocks) ~= "table" then return nil end
  for _, block in ipairs(listed.blocks) do
    if block.label == LABEL then return block.block_id end
  end
  return nil
end

function M.setup(opts)
  local bin = opts.bin

  local function open_picker(ctx)
    local _, err = rex.session.new_layer{
      session_id = ctx.session_id,
      bounds = BOUNDS,
      focus = true,
      layout = { block = { flavor = SHELL, label = LABEL, options = {
        shell = "none",
        command = { bin, "prompts", "pick", "--session", ctx.session_id, "--target", ctx.block_id },
      } } },
    }
    if err ~= nil then error("HemLock: couldn't open the prompt picker: " .. tostring(err), 0) end
  end

  local actions = {
    open = {
      title = "HemLock: Prompts…",
      description = "Pick a prompt from your library and paste it into this pane, with its"
        .. " {{variables}} filled in. Run again to close the picker.",
      keywords = "hemlock prompt prompts library snippet paste claude codex template",
      run = function(ctx)
        require_local_pane(ctx)
        local popup = find_popup(ctx.session_id)
        if popup ~= nil then
          rex.call("block.close", { session_id = ctx.session_id, block_id = popup })
          return
        end
        open_picker(ctx)
      end,
    },
    paste = {
      title = "HemLock: Paste Prompt",
      description = "Paste the prompt with this id into this pane. A prompt with variables opens"
        .. " the picker on its form.",
      keywords = "hemlock prompt paste snippet",
      args = { name = "string" },
      run = function(ctx, args)
        require_local_pane(ctx)
        -- Detached: the binary calls back into Rex, and may open the picker.
        local _, err = rex.exec.start({
          bin, "prompts", "paste", args.name, "--session", ctx.session_id, "--target", ctx.block_id,
        }, { detach = true })
        if err ~= nil then error("HemLock: couldn't paste (" .. tostring(err) .. ")", 0) end
      end,
    },
  }

  for _, planned in ipairs(opts.actions) do
    local spec = actions[planned.name]
    if spec ~= nil then
      rex.action{
        name = planned.action,
        title = spec.title,
        description = spec.description,
        category = "HemLock",
        keywords = spec.keywords,
        args = spec.args,
        run = spec.run,
      }
      if planned.key ~= nil then rex.bind(planned.key, planned.action) end
    else
      rex.log("warn", "hemlock: prompts has no action " .. tostring(planned.name))
    end
  end
end

return M
