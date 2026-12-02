-- Fork: paths a reply names without a link (ds/fork_path_runs,
-- screens/chat/fork_path_links): linked when they name a file on this Mac,
-- opened in the chat's panel at their line, outside its folder too.

local Runs = require("../ds/fork_path_runs")
local FileLinks = require("../screens/chat/file_links")

-- A resolver that knows a few paths, as fork_path_links answers them.
local KNOWN = {
	["src/lib.rs:12"] = "file:///w/src/lib.rs#L12",
	["/tmp/out.log"] = "file:///tmp/out.log",
	["~/notes.md"] = "file:///Users/me/notes.md",
}
local chip = function(_t: string): any
	return nil
end
Runs.attach(chip, function(text: string, _kind: string): string?
	return KNOWN[text]
end)

local function shape(list: { any }): string
	local out = {}
	for _, r in list do
		table.insert(out, if r.a then `[{r.x}]({r.a})` else r.x)
	end
	return table.concat(out, "|")
end

test("code, words and links naming a file become links; the rest stays", function()
	expect(shape(Runs.linked({ { x = "src/lib.rs:12", c = true } }, chip))).to_be("[src/lib.rs:12](file:///w/src/lib.rs#L12)")
	expect(shape(Runs.linked({ { x = "missing.rs", c = true } }, chip))).to_be("missing.rs")
	expect(shape(Runs.linked({ { x = "the log at /tmp/out.log, then (see /tmp/out.log)." } }, chip)))
		.to_be("the log at |[/tmp/out.log](file:///tmp/out.log)|, then (see |[/tmp/out.log](file:///tmp/out.log)|).")
	expect(shape(Runs.linked({ { x = "notes", a = "~/notes.md" } }, chip))).to_be("[notes](file:///Users/me/notes.md)")
	expect(shape(Runs.linked({ { x = "a chat", a = "zeron-chat:s1" } }, chip))).to_be("[a chat](zeron-chat:s1)")
	expect(shape(Runs.linked({ { x = "https://example.com/tmp/out.log" } }, chip))).to_be("https://example.com/tmp/out.log")
	-- (A page with no resolver: its runs as they were.)
	local list = { { x = "src/lib.rs:12", c = true } }
	expect(Runs.linked(list, function() end)).to_be(list)
end)

test("a linked path reads back as its file and line", function()
	local r = FileLinks.resolve("file:///work/atlas/src/lib.rs#L12C3-L14", "/work/atlas") :: any
	expect(`{r.path}|{r.line}|{r.column}|{r.end_line}|{r.outside or false}`).to_be("src/lib.rs|12|3|14|false")
	local o = FileLinks.resolve("file:///work/atlas/Makefile", "/work/atlas") :: any
	expect(o.path).to_be("Makefile")
	local away = FileLinks.resolve("file:///tmp/a%20b.log#L3", "/work/atlas") :: any
	expect(`{away.path}|{away.line}|{away.outside}`).to_be("/tmp/a b.log|3|true")
	local p, line, column, last = FileLinks.location("src/lib.rs:12:5")
	expect(`{p}|{line}|{column}|{last}`).to_be("src/lib.rs|12|5|nil")
	expect((FileLinks.location("src/lib.rs:0"))).to_be(false)
end)

test("a reply's paths open in the session's panel, at their line", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	app:command("go_s2")
	app:frames(30)
	app:command("path_turn")
	app:frames(30)
	expect(app:has('role:link ~"missing.rs"')).to_be(false)
	expect(app:has('role:link "src"')).to_be(false)
	app:click('role:link ~"src/lib.rs:12"')
	app:click('role:link ~"Makefile"')
	app:click('role:link "/tmp/out.log"')
	app:click('role:link "my notes"')
	app:frames(5)
	local calls = app:state("calls")
	expect(calls).to_contain("open_file:s2:src/lib.rs@12")
	expect(calls).to_contain("open_file:s2:Makefile")
	expect(calls).to_contain("open_file:s2:/tmp/out.log")
	expect(calls).to_contain("open_file:s2:/Users/me/notes.md")
	expect(app:error()).to_be(nil)
end)

test("a chat on another device links none of them", function()
	local app = mount("chat_fixture.luau")
	app:resize(900, 700)
	app:command("go_s2")
	app:frames(30)
	app:command("session_on_box")
	app:frames(10)
	app:command("path_turn")
	app:frames(30)
	expect(app:has('role:link "/tmp/out.log"')).to_be(false)
	expect(app:has('role:link ~"src/lib.rs:12"')).to_be(false)
	expect(app:error()).to_be(nil)
end)
