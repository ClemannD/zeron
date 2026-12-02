-- Fork: what a path in a chat's reply names, for ds/fork_path_runs to make
-- it a link. Only a chat on this Mac: its paths are looked up on this disk
-- (`fork.path_kind`, src/files/fork_paths.rs). A path naming a file becomes
-- a `file://` link to its whole path, its line kept (`#L12C5-L20`), which
-- screens/chat/file_links `resolve` reads back: inside the chat's folder, a
-- file of the folder (its chip, opened in the panel); outside it, a file
-- the viewer opens read-only.
--
--   ForkPathLinks.resolver(session)   ds/fork_path_runs' resolver
--   ForkPathLinks.opens(r, session)   whether a resolved link opens
--
--   a relative path   against the chat's folder (`Makefile`, `src/a.rs:12`)
--   an absolute one   as it is (`/etc/hosts`, `~/notes.md`)
--
-- Folders, missing files and anything else stay as they were written.
-- What's found is kept; what isn't is looked for again after a few seconds
-- (a file the agent is about to write).

local FileLinks = require("@app/screens/chat/file_links")
local Links = require("@ds/links")
local sessions = require("@account/sessions")

local MISSING_FOR = 3
local LONGEST = 1024

local M = {}

type Found = { path: string?, at: number }
local found: { [string]: Found } = {}

-- The file at `path` (absolute, or `~/`) on this Mac, its whole path; nil
-- for a folder or nothing. (A fixture stands in for it.)
function M.probe(path: string): string?
	local ok, r = pcall(ui.call_sync, "fork.path_kind", path)
	return if ok and type(r) == "table" and r.kind == "file" and type(r.path) == "string" then r.path else nil
end

-- What's been looked up, forgotten (a fixture's probe changed).
function M.forget()
	found = {}
end

local function file_at(path: string): string?
	local kept = found[path]
	local now = os.time()
	if kept and (kept.path or now - kept.at < MISSING_FOR) then
		return kept.path
	end
	local file = M.probe(path)
	found[path] = { path = file, at = now }
	return file
end

local function encode(path: string): string
	return (string.gsub(path, "[^%w%-%._~/]", function(c: string): string
		return string.format("%%%02X", string.byte(c))
	end))
end

-- No empty, `.` or `..` part; no `\` or control characters.
local function clean(path: string): boolean
	if string.find(path, "[\\%c]") then
		return false
	end
	for part in string.gmatch(path, "[^/]+") do
		if part == "." or part == ".." then
			return false
		end
	end
	return not string.find(path, "//", 1, true)
end

-- Whether session `s` runs on this Mac (its files are on this disk).
function M.here(s: any?): boolean
	return s ~= nil and (s.device == nil or s.device == (sessions.now:peek() :: any).here)
end

-- A link `r` (screens/chat/file_links `resolve`) the chat of session `s`
-- opens in its panel: one of its folder's, or, on this Mac, any file.
function M.opens(r: any?, s: any?): boolean
	return r ~= nil and (not r.outside or M.here(s))
end

function M.resolver(session: () -> any?): (text: string, kind: string) -> string?
	return function(text: string, kind: string): string?
		local s = session()
		if not s or not M.here(s) or #text == 0 or #text > LONGEST then
			return nil
		end
		local cwd: string? = if type(s.cwd) == "string" and s.cwd ~= "" then s.cwd else nil
		if kind == "link" then
			-- (A link the chat's own file links take, or the web's, is theirs.)
			if Links.web(text) or string.find(text, "://", 1, true) or FileLinks.resolve(text, cwd) then
				return nil
			end
		end
		if string.find(text, "[\n\r\t]") or string.find(text, "://", 1, true) or string.sub(text, 1, 7) == "mailto:" then
			return nil
		end
		-- (A path is one token: space round it means prose.)
		if string.match(text, "^%s") or string.match(text, "%s$") then
			return nil
		end
		local path, line, column, last = FileLinks.location(text)
		if not path or path == "" then
			return nil
		end
		local p = path :: string
		if string.find(p, "%", 1, true) and kind == "link" then
			p = string.gsub(p, "%%(%x%x)", function(h: string): string
				return string.char(tonumber(h, 16) :: number)
			end)
		end
		p = string.gsub(p, "/+$", "")
		if p == "" or not clean(p) then
			return nil
		end
		local whole: string
		if string.sub(p, 1, 1) == "/" or string.sub(p, 1, 2) == "~/" then
			whole = p
		elseif string.sub(p, 1, 1) == "~" or string.match(p, "^%a[%w%+%-%.]*:") or not cwd then
			return nil
		else
			whole = `{(string.gsub(cwd :: string, "/+$", ""))}/{p}`
		end
		local file = file_at(whole)
		if not file then
			return nil
		end
		local at = ""
		if line then
			at = `#L{line}{if column then `C{column}` else ""}{if last then `-L{last}` else ""}`
		end
		return `file://{encode(file)}{at}`
	end
end

return M
