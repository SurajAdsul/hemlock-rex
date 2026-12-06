-- HemLock agents: "HemLock: Choose Agent" opens `hl agents` in a popup, to
-- pick the agent CLI that receives sends and asks. Run again to close it.
-- ⇧⌘A tells the HemLock viewer in this tab (the focused pane, else
-- another pane in the tab) to ask an agent about its line or selection.

local M = {}

local SHELL = "com.superlogical.terminal.shell"
local LABEL = "hemlock:agents"
local BOUNDS = { 0.25, 0.2, 0.5, 0.5 }

local function trim(text)
  return (tostring(text or ""):gsub("^%s+", ""):gsub("%s+$", ""))
end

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

  local actions = {
    choose = {
      title = "HemLock: Choose Agent",
      description = "Choose the agent CLI that receives sends and asks, or any agent pane.",
      keywords = "hemlock agent agents claude codex opencode gemini cursor choose send ask",
      run = function(ctx)
        if ctx.server ~= nil then
          error("HemLock agents work in local sessions only (for now).", 0)
        end
        if ctx.session_id == nil then
          error("HemLock: open a session first.", 0)
        end
        local popup = find_popup(ctx.session_id)
        if popup ~= nil then
          rex.call("block.close", { session_id = ctx.session_id, block_id = popup })
          return
        end
        local _, err = rex.session.new_layer{
          session_id = ctx.session_id,
          bounds = BOUNDS,
          focus = true,
          layout = { block = { flavor = SHELL, label = LABEL, options = { command = { bin, "agents" } } } },
        }
        if err ~= nil then error("HemLock: couldn't open the agent picker: " .. tostring(err), 0) end
      end,
    },
    ask = {
      title = "HemLock: Ask Agent About Selection",
      description = "Ask an agent about the line or selection in this tab's hl diff.",
      keywords = "hemlock agent ask question selection line diff claude codex",
      -- With a question, it's asked at once; without, the viewer opens its
      -- small box over the diff to type one.
      args = { question = "string?" },
      run = function(ctx, args)
        if ctx.server ~= nil then
          error("HemLock agents work in local sessions only (for now).", 0)
        end
        if ctx.session_id == nil or ctx.block_id == nil then
          error("HemLock: open hl diff first, then ⇧⌘A asks about its line or selection.", 0)
        end
        local argv = { bin, "rex", "tell", ctx.block_id, "ask", "--session", ctx.session_id }
        local question = args and args.question or ""
        if question:match("%S") then
          table.insert(argv, "--question")
          table.insert(argv, question)
        end
        local result, err = rex.exec(argv, { timeout = 5 })
        if result == nil then error("HemLock: couldn't run " .. tostring(bin) .. " (" .. tostring(err) .. ")", 0) end
        if not result.ok then
          local why = trim(result.stderr):gsub("^[Ee]rror:%s*", "")
          error("HemLock: " .. (why ~= "" and why or "the viewer didn't answer"), 0)
        end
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
      rex.log("warn", "hemlock: agents has no action " .. tostring(planned.name))
    end
  end
end

return M
