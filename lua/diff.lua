-- HemLock diff review: ⇧⌘D opens `hl diff` for the pane you're in, and
-- the palette has staged and branch versions. The binary decides where
-- (`hemlock rex place`, by [diff] open): a pane at a shell prompt gets the
-- command typed, a pane already showing HemLock switches in place, and a
-- busy pane gets a split to the right.

local M = {}

local SHELL = "com.superlogical.terminal.shell"
local LABEL = "hemlock:diff"

local function trim(text)
  return (tostring(text or ""):gsub("^%s+", ""):gsub("%s+$", ""))
end

function M.setup(opts)
  local bin = opts.bin

  local function opener(args)
    return function(ctx)
      if ctx.server ~= nil then
        error("HemLock diff review works in local sessions only (for now).", 0)
      end
      if ctx.session_id == nil then
        error("HemLock: open a session first.", 0)
      end
      if ctx.block_id == nil then
        local command = { bin }
        for _, arg in ipairs(args) do table.insert(command, arg) end
        local _, err = rex.session.new_window{
          session_id = ctx.session_id,
          layout = { block = { flavor = SHELL, label = LABEL, options = { command = command } } },
        }
        if err ~= nil then error("HemLock: couldn't open a tab: " .. tostring(err), 0) end
        return
      end
      local argv = { bin, "rex", "place", ctx.block_id, LABEL, "--session", ctx.session_id, "--" }
      for _, arg in ipairs(args) do table.insert(argv, arg) end
      -- Waits for place, which calls back into Rex to type, split or
      -- switch, so its error reaches you as Rex's message.
      local result, err = rex.exec(argv, { timeout = 10 })
      if result == nil then error("HemLock: couldn't run " .. tostring(bin) .. " (" .. tostring(err) .. ")", 0) end
      if not result.ok then
        local why = trim(result.stderr):gsub("^[Ee]rror:%s*", "")
        error("HemLock: couldn't open the diff" .. (why ~= "" and (": " .. why) or ""), 0)
      end
    end
  end

  local actions = {
    open = {
      title = "HemLock: Review Diff",
      description = "Everything uncommitted in this pane's repo (staged, unstaged and untracked),"
        .. " side by side, reloading as files change.",
      keywords = "hemlock diff review changes uncommitted working tree git",
      run = opener({ "diff" }),
    },
    staged = {
      title = "HemLock: Review Staged Changes",
      description = "The changes staged for the next commit in this pane's repo.",
      keywords = "hemlock diff review staged index cached git",
      run = opener({ "diff", "--staged" }),
    },
    branch = {
      title = "HemLock: Review This Branch",
      description = "This branch's changes, committed or not, against the base branch it started from.",
      keywords = "hemlock diff review branch merge base main pr git",
      run = opener({ "diff", "--branch" }),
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
        run = spec.run,
      }
      if planned.key ~= nil then rex.bind(planned.key, planned.action) end
    else
      rex.log("warn", "hemlock: diff has no action " .. tostring(planned.name))
    end
  end
end

return M
