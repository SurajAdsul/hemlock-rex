-- HemLock pull requests: ⇧⌘G opens `hl pr` for the pane you're in. The
-- binary decides where (`hemlock rex place`): a pane at a shell prompt
-- gets the command typed, a pane already showing HemLock switches in
-- place, and a busy pane gets a split to the right.

local M = {}

local SHELL = "com.superlogical.terminal.shell"
local LABEL = "hemlock:pulls"

function M.setup(opts)
  local bin = opts.bin

  local actions = {
    open = {
      title = "HemLock: Pull Requests",
      description = "PRs and issues for this pane's repo, or your queue of PRs across repos,"
        .. " grouped by what needs you.",
      keywords = "hemlock pr prs pull request requests issues review github queue",
      run = function(ctx)
        if ctx.server ~= nil then
          error("HemLock pull requests work in local sessions only (for now).", 0)
        end
        if ctx.session_id == nil then
          error("HemLock: open a session first.", 0)
        end
        if ctx.block_id == nil then
          local _, err = rex.session.new_window{
            session_id = ctx.session_id,
            layout = { block = { flavor = SHELL, label = LABEL, options = { command = { bin, "pr" } } } },
          }
          if err ~= nil then error("HemLock: couldn't open a tab: " .. tostring(err), 0) end
          return
        end
        -- Detached: place calls back into Rex to type, split or switch.
        local _, err = rex.exec.start({
          bin, "rex", "place", ctx.block_id, LABEL, "--session", ctx.session_id, "--", "pr",
        }, { detach = true })
        if err ~= nil then error("HemLock: couldn't open pull requests (" .. tostring(err) .. ")", 0) end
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
        run = spec.run,
      }
      if planned.key ~= nil then rex.bind(planned.key, planned.action) end
    else
      rex.log("warn", "hemlock: pulls has no action " .. tostring(planned.name))
    end
  end
end

return M
