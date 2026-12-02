-- Fork: file paths in a document's words, made links where the page says
-- they name a file (screens/chat/fork_path_links). ds/markdown runs a
-- paragraph's runs through `linked` before it draws them, so each kind
-- becomes a link to the file the page found:
--
--   inline code       `src/lib.rs:12`, `~/notes.md`, `Makefile`
--   plain words       a word with a `/` in it: src/lib.rs:12, /tmp/a.log
--   a link            one the page's own file links don't take: [notes](~/notes.md)
--
-- A path with nothing behind it stays as it was written.
--
-- The page's resolver rides on its `link_chip` function (`attach`), so the
-- transcript and markdown props carry nothing new: one line in
-- screens/chat/link_chips and one in ds/markdown's `runs`.
--
--   resolve(text, kind) -> target?   kind: "code" | "word" | "link"

local M = {}

export type Resolve = (text: string, kind: string) -> string?

-- Resolvers by the `link_chip` they came with (weak: a page gone lets go).
local by_chip: { [any]: Resolve } = setmetatable({}, { __mode = "k" }) :: any

function M.attach(chip: any, resolve: Resolve)
	by_chip[chip] = resolve
end

function M.of(chip: any): Resolve?
	return if chip then by_chip[chip] else nil
end

-- Words that end a sentence, or close a bracket the path didn't open:
-- left out of a path written in prose.
local function trimmed(word: string): string
	while #word > 0 do
		local last = string.sub(word, -1)
		if string.find(".,;:!?'\"`", last, 1, true) then
			word = string.sub(word, 1, -2)
		elseif last == ")" and select(2, string.gsub(word, "%(", "")) < select(2, string.gsub(word, "%)", "")) then
			word = string.sub(word, 1, -2)
		else
			break
		end
	end
	return word
end

-- A run's plain words cut where a path names a file: the pieces, or nil
-- when none does.
local function split_words(r: any, resolve: Resolve): { any }?
	local x = r.x
	if type(x) ~= "string" or not string.find(x, "/", 1, true) then
		return nil
	end
	local pieces: { any } = {}
	local copied = 1
	-- (A word: anything between spaces and brackets.)
	for s, word in string.gmatch(x, "()([^%s%(%)%[%]{}<>\"'`,;|]+)") do
		local s_ = s :: number
		-- (An opening bracket kept out: "(see src/a.rs)".)
		local path = trimmed(word)
		if string.find(path, "/", 1, true) and not string.find(path, "://", 1, true) then
			local target = resolve(path, "word")
			if target then
				if s_ > copied then
					local before = table.clone(r)
					before.x = string.sub(x, copied, s_ - 1)
					table.insert(pieces, before)
				end
				local link = table.clone(r)
				link.x = path
				link.a = target
				table.insert(pieces, link)
				copied = s_ + #path
			end
		end
	end
	if #pieces == 0 then
		return nil
	end
	if copied <= #x then
		local rest = table.clone(r)
		rest.x = string.sub(x, copied)
		table.insert(pieces, rest)
	end
	return pieces
end

-- `list` with its paths made links (the same list when none is).
function M.linked(list: { any }, chip: any): { any }
	local resolve = M.of(chip)
	if not resolve then
		return list
	end
	local out: { any }? = nil
	for i, r in list do
		local pieces: { any }? = nil
		if r.img or (r :: any).attached then
			pieces = nil
		elseif r.a then
			if type(r.a) == "string" and not string.match(r.a, "^zeron%-") and not string.match(r.a, "^zgx:") then
				local target = resolve(r.a, "link")
				if target then
					local link = table.clone(r)
					link.a = target
					pieces = { link }
				end
			end
		elseif r.c then
			local target = if type(r.x) == "string" then resolve(r.x, "code") else nil
			if target then
				local link = table.clone(r)
				link.a = target
				pieces = { link }
			end
		else
			pieces = split_words(r, resolve)
		end
		if pieces and not out then
			out = table.move(list, 1, i - 1, 1, {})
		end
		if out then
			table.move(pieces or { r }, 1, #(pieces or { r }), #out + 1, out)
		end
	end
	return out or list
end

return M
