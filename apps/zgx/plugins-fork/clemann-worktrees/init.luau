local zeron = require("./zeron")("clemann-worktrees")

-- Worktrees: a sidebar page listing this device's chat worktrees with their
-- sizes, and what removing each folder would lose. The engine decides what
-- is safe (crates/engine/src/rpc/fork_worktrees.rs) and checks again when
-- asked to remove one; this plugin only shows its answers and asks.
--
-- The calls go through the fork's bridge (apps/zgx/src/plugins/fork_bridge.rs),
-- which Zeron opens to this plugin alone: `plugin.clemann-worktrees.fork_card`.

local Settings = require("@ds/settings")
local Button = require("@ds/button")
local Badge = require("@ds/badge")
local EmptyState = require("@ds/empty_state")

local CALL = "plugin.clemann-worktrees.fork_card"
local CHECK_EVERY = 15 * 60
local DISK_EVERY = 5 * 60
local MB = 1024 * 1024
local GB = 1024 * MB

local listing = ui.state("clemann_worktrees.listing", nil :: any)
local version = ui.state("clemann_worktrees.version", 0)
local loading = ui.state("clemann_worktrees.loading", false)
local failed = ui.state("clemann_worktrees.failed", nil :: string?)
local removing = ui.state("clemann_worktrees.removing", {} :: { [string]: boolean })
local confirming = ui.state("clemann_worktrees.confirming", nil :: string?)

-- Paths already announced as removable, so each is announced once.
local announced = zeron.store("announced", {})
-- Whether the low-disk warning is showing, so it fires once per drop.
local warned_low = zeron.store("warned_low", false)

local function message(err: any): string
	local m = if type(err) == "table" and err.message then tostring(err.message) else tostring(err)
	if string.find(m, "fork_card", 1, true) or m == "no_bridge" then
		return "Update Zeron to manage worktrees from here"
	end
	return m
end

-- The bridge, as a promise; a build without it refuses the call up front,
-- which fails the promise instead of the page.
local function call(arg: { [string]: any }): any
	local ok, promise = pcall(ui.call, CALL, arg)
	if ok then
		return promise
	end
	return {
		after = function(_self: any, _done: any, fail: ((any) -> ())?)
			if fail then
				fail({ message = "no_bridge" })
			end
		end,
	}
end

local function size(bytes: number?): string
	if bytes == nil then
		return "…"
	end
	if bytes >= GB then
		return string.format("%.1f GB", bytes / GB)
	end
	return string.format("%d MB", math.floor(bytes / MB))
end

local function folder(path: string): string
	return string.match(path, "([^/\\]+)[/\\]*$") or path
end

local function plural(n: number, one: string, many: string): string
	return if n == 1 then `1 {one}` else `{n} {many}`
end

local function removable(v: any): { any }
	local out = {}
	for _, w in (if v then v.worktrees else nil) or {} do
		if w.removable then
			table.insert(out, w)
		end
	end
	return out
end

local function bytes_of(list: { any }): number
	local n = 0
	for _, w in list do
		n += w.sizeBytes or 0
	end
	return n
end

local function refresh(done: ((any) -> ())?)
	loading:set(true)
	call({ op = "list" }):after(function(v: any)
		listing:set(v)
		failed:set(nil)
		loading:set(false)
		version:set(version:peek() + 1)
		if done then
			done(v)
		end
	end, function(err: any)
		failed:set(message(err))
		loading:set(false)
		version:set(version:peek() + 1)
	end)
end

local function set_removing(path: string, on: boolean)
	local now = table.clone(removing:peek())
	now[path] = if on then true else nil
	removing:set(now)
end

-- Removes worktrees one after another, then refreshes once. `discard` deletes
-- ignored files that exist only there; only a confirmed click passes it.
local function remove_each(list: { any }, archive: boolean, quiet: boolean?, discard: boolean?)
	local i = 0
	local removed = 0
	local function next_one()
		i += 1
		local w = list[i]
		if w == nil then
			if removed > 0 and list[2] ~= nil then
				zeron.toast(`Removed {plural(removed, "worktree", "worktrees")}`)
			end
			refresh()
			return
		end
		set_removing(w.path, true)
		call({ op = "remove", path = w.path, archive_chats = archive, discard_local = discard == true }):after(function(r: any)
			set_removing(w.path, false)
			removed += 1
			if list[2] == nil and not quiet then
				zeron.toast(if r.branchDeleted then `Removed {folder(w.path)} and its merged branch` else `Removed {folder(w.path)}`)
			end
			next_one()
		end, function(err: any)
			set_removing(w.path, false)
			zeron.toast(`{folder(w.path)}: {message(err)}`)
			next_one()
		end)
	end
	next_one()
end

local function low_disks(v: any): { any }
	local limit = (tonumber(zeron.setting("low_disk_gb"):peek()) or 50) * GB
	local out = {}
	if limit <= 0 then
		return out
	end
	for _, d in (if v then v.disks else nil) or {} do
		if d.availableBytes < limit then
			table.insert(out, d)
		end
	end
	return out
end

local function check_disk()
	call({ op = "disk" }):after(function(v: any)
		local low = low_disks(v)
		if #low == 0 then
			warned_low:set(false)
			return
		end
		if warned_low:peek() then
			return
		end
		warned_low:set(true)
		local d = low[1]
		zeron.notify {
			title = `Only {size(d.availableBytes)} free on this Mac`,
			body = "Open Worktrees in the sidebar to see which worktrees use the most space.",
		}
	end, function() end)
end

local function check_finished()
	refresh(function(v: any)
		local finished = removable(v)
		if #finished == 0 then
			return
		end
		if zeron.setting("auto_remove"):peek() == true then
			remove_each(finished, false, true)
			zeron.toast(`Removing {plural(#finished, "finished worktree", "finished worktrees")} ({size(bytes_of(finished))})`)
			return
		end
		if zeron.setting("offer"):peek() == false then
			return
		end
		local seen = table.clone(announced:peek() :: any)
		local fresh = 0
		for _, w in finished do
			if not seen[w.path] then
				fresh += 1
				seen[w.path] = true
			end
		end
		if fresh == 0 then
			return
		end
		announced:set(seen)
		zeron.notify {
			title = `{plural(#finished, "finished worktree", "finished worktrees")} can be removed`,
			body = `{size(bytes_of(finished))}. Their work is merged and their chats are archived. Open Worktrees in the sidebar to remove them.`,
		}
	end)
end

zeron.every(CHECK_EVERY, check_finished)
zeron.every(DISK_EVERY, check_disk)
check_disk()
check_finished()

local function status(w: any): (string, string)
	if w.missing then
		return "Folder gone", "warning"
	elseif #w.blockers > 0 then
		return "Has work", "danger"
	elseif w.removable then
		return "Finished", "success"
	end
	for _, c in w.chats do
		if c.busy then
			return "Running", "info"
		end
	end
	if #(w.localFiles or {}) > 0 then
		return "Local files", "warning"
	elseif w.finished then
		return "Merged", "neutral"
	elseif w.pullRequest then
		return `PR #{w.pullRequest.number} {w.pullRequest.state}`, if w.pullRequest.state == "merged" then "success" else "neutral"
	end
	return "In progress", "neutral"
end

local function describe(w: any): string
	local parts = {}
	table.insert(parts, w.branch or "detached HEAD")
	if #w.blockers > 0 then
		table.insert(parts, table.concat(w.blockers, " "))
	else
		local open = 0
		for _, c in w.chats do
			if not c.archived then
				open += 1
			end
		end
		if open > 0 then
			table.insert(parts, `used by {plural(open, "chat", "chats")}`)
		end
		if w.ahead and w.ahead > 0 and w.defaultRef then
			table.insert(parts, `{plural(w.ahead, "commit", "commits")} not on {w.defaultRef}`)
		end
		if w.localOnly and w.localOnly > 0 then
			table.insert(parts, `{plural(w.localOnly, "commit", "commits")} only on this Mac (the branch is kept)`)
		end
	end
	local kept = w.localFiles or {}
	if #kept > 0 then
		local shown = table.concat(kept, ", ", 1, math.min(#kept, 3))
		local more = if #kept > 3 then ` and {#kept - 3} more` else ""
		table.insert(parts, `ignored by git and only here: {shown}{more}`)
	end
	if not w.managed then
		table.insert(parts, "made outside Zeron")
	end
	return table.concat(parts, " · ")
end

local function remove_button(w: any): Node?
	if w.missing or #w.blockers > 0 then
		return nil
	end
	for _, c in w.chats do
		if c.busy then
			return nil
		end
	end
	local open = 0
	for _, c in w.chats do
		if not c.archived then
			open += 1
		end
	end
	local kept = #(w.localFiles or {})
	return Button {
		function(): string
			if removing:get()[w.path] then
				return "Removing…"
			elseif confirming:get() == w.path then
				local what = if kept > 0 then "delete local files too" else "remove folder"
				return if open > 0 then `Archive {plural(open, "chat", "chats")}, {what}` elseif kept > 0 then "Delete local files too" else "Remove folder"
			end
			return "Remove"
		end,
		tone = "secondary",
		size = "sm",
		disabled = function(): boolean
			return removing:get()[w.path] == true
		end,
		on_click = function()
			if confirming:peek() ~= w.path then
				confirming:set(w.path)
				return
			end
			confirming:set(nil)
			remove_each({ w }, open > 0, false, kept > 0)
		end,
	}
end

local function worktree_row(w: any): Node
	local label, tone = status(w)
	local measured = if w.sizeBytes then size(w.sizeBytes) elseif w.sizing then "Measuring…" else ""
	return Settings.Row {
		label = folder(w.path),
		description = describe(w),
		badge = Badge.Badge { label, tone = tone :: any, size = "sm" },
		control = ui.row {
			gap = "$space.3",
			items = "center",
			shrink = 0,
			ui.text { measured, class = "worktree-size", tabular = true, text_size = "$font.size.sm", color = "$text.secondary" },
			remove_button(w),
		},
		truncate = true,
	}
end

local function disk_rows(v: any): { Node }
	local rows = {}
	local low = {}
	for _, d in low_disks(v) do
		low[d.path] = true
	end
	for _, d in v.disks or {} do
		table.insert(rows, Settings.Row {
			label = d.path,
			description = `{size(d.availableBytes)} free of {size(d.totalBytes)}`,
			badge = if low[d.path] then Badge.Badge { "Low", tone = "danger", size = "sm" } else nil,
		})
	end
	return rows
end

local function content(): Node
	local v = listing:peek()
	if v == nil then
		return EmptyState {
			icon = "git-branch",
			title = failed:peek() or "Looking for worktrees…",
		}
	end
	local all = v.worktrees or {}
	local finished = removable(v)
	local parts: { any } = {}
	if failed:peek() then
		table.insert(parts, ui.text { failed:peek(), color = "$text.secondary", wrap = true })
	end
	table.insert(parts, Settings.Section { title = "Disk", Settings.Group(disk_rows(v) :: any) })

	local repos: { string } = {}
	local by_repo: { [string]: { any } } = {}
	for _, w in all do
		if by_repo[w.repoPath] == nil then
			by_repo[w.repoPath] = {}
			table.insert(repos, w.repoPath)
		end
		table.insert(by_repo[w.repoPath], w)
	end
	table.sort(repos, function(a, b)
		return folder(a) < folder(b)
	end)
	for _, repo in repos do
		local list = by_repo[repo]
		table.sort(list, function(a, b)
			return (a.sizeBytes or 0) > (b.sizeBytes or 0)
		end)
		local rows = {}
		local gone = 0
		for _, w in list do
			table.insert(rows, worktree_row(w))
			if w.missing then
				gone += 1
			end
		end
		local prune = if gone > 0
			then Button {
				`Prune {plural(gone, "missing folder", "missing folders")}`,
				tone = "secondary",
				size = "sm",
				on_click = function()
					call({ op = "prune", repo = repo }):after(function(r: any)
						if r.skipped and #r.skipped > 0 then
							zeron.toast(`Kept them: {table.concat(r.skipped, " ")}`)
						else
							zeron.toast(`Pruned {plural(r.pruned or 0, "entry", "entries")}`)
						end
						refresh()
					end, function(err: any)
						zeron.toast(message(err))
					end)
				end,
			}
			else nil
		table.insert(parts, Settings.Section {
			title = folder(repo),
			description = `{repo} · {size(bytes_of(list))}`,
			trail = prune,
			Settings.Group(rows :: any),
		})
	end
	if #all == 0 then
		table.insert(parts, EmptyState { icon = "git-branch", title = "No worktrees on this Mac" })
	end

	return Settings.Page {
		title = "Worktrees",
		description = `{plural(#all, "worktree", "worktrees")}, {size(bytes_of(all))}. A folder can be removed once it has no uncommitted changes; a branch with unmerged commits is kept.`,
		trail = ui.row {
			gap = "$space.2",
			Button {
				function(): string
					return if loading:get() then "Refreshing…" else "Refresh"
				end,
				tone = "ghost",
				size = "sm",
				on_click = function()
					refresh()
				end,
			},
			if #finished > 0
				then Button {
					`Remove {plural(#finished, "finished worktree", "finished worktrees")} ({size(bytes_of(finished))})`,
					tone = "secondary",
					size = "sm",
					on_click = function()
						remove_each(finished, false)
					end,
				}
				else nil,
		},
		table.unpack(parts),
	}
end

zeron.page {
	id = "worktrees",
	title = "Worktrees",
	icon = "git-branch",
	build = function(_page: any): Node
		refresh()
		-- Sizes arrive as the engine measures them.
		ui.every(30000, function()
			refresh()
		end)
		return ui.scroll {
			w_full = true,
			h_full = true,
			ui.column {
				w_full = true,
				items = "center",
				px = "$space.6",
				pt = "$space.6",
				pb = "$space.8",
				ui.presence(function(): string
					return tostring(version:get())
				end, function(_v: string): Node
					return content()
				end),
			},
		}
	end,
}
