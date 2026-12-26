--[[
  VLC Watch Party - VLC 3.0 interface script.

  Listens on 127.0.0.1 only. The desktop app launches VLC with a random port
  and a one-time password, connects, and drives playback.

  Requests:  <id> <command> [argument]\n
  Replies:   <id> ok [key=value ...]\n   or   <id> err <reason>\n

  The first request on a connection must be:  <id> auth <password>
  There is deliberately no command that opens a file or runs anything.
]]

local VERSION = 1
local MAX_LINE = 4096
local MAX_CLIENTS = 8
local STATES = { [0] = "stopped", "opening", "playing", "paused", "ended", "error" }
local PLAYING, PAUSED = 2, 3

local port = tonumber(config.port)
-- Named "password" because VLC masks that key when it logs --lua-config.
local password = config.password

local function log(text) vlc.msg.info("[watchparty] " .. text) end

local function encode(text)
  return (text:gsub("[^%w%-%._~]", function(c) return string.format("%%%02X", c:byte()) end))
end

local function need_input()
  local input = vlc.object.input()
  if not input then error("no-media", 0) end
  return input
end

local function number_arg(arg, low, high)
  local n = tonumber(arg)
  -- "n ~= n" rejects NaN.
  if not n or n ~= n or n < low or n > high then error("bad-argument", 0) end
  return n
end

local commands = {}

function commands.get()
  local input = vlc.object.input()
  if not input then return "state=stopped" end
  local state = STATES[vlc.var.get(input, "state")] or "error"
  local item = vlc.input.item()
  return string.format("state=%s time=%.0f length=%.0f rate=%.4f uri=%s",
    state,
    vlc.var.get(input, "time"),
    vlc.var.get(input, "length"),
    vlc.var.get(input, "rate"),
    item and encode(item:uri() or "") or "")
end

function commands.play()
  local input = vlc.object.input()
  if input then vlc.var.set(input, "state", PLAYING) else vlc.playlist.play() end
end

function commands.pause()
  vlc.var.set(need_input(), "state", PAUSED)
end

function commands.seek(arg)
  -- Microseconds; the upper bound is 100 hours.
  vlc.var.set(need_input(), "time", number_arg(arg, 0, 3.6e11))
end

function commands.rate(arg)
  vlc.var.set(need_input(), "rate", number_arg(arg, 0.25, 4))
end

function commands.quit()
  vlc.misc.quit()
end

local clients = {}

local function send(fd, text)
  local data = text .. "\n"
  while #data > 0 do
    local sent = vlc.net.send(fd, data)
    if not sent or sent <= 0 then return false end
    data = data:sub(sent + 1)
  end
  return true
end

local function drop(fd)
  clients[fd] = nil
  vlc.net.close(fd)
end

-- Returns false when the connection must be closed.
local function handle(fd, client, line)
  local id, name, arg = line:match("^(%d+) (%l+) ?(.*)$")
  if not id then return false end
  if not client.authed then
    if name ~= "auth" or arg ~= password then
      log("rejected a connection")
      return false
    end
    client.authed = true
    return send(fd, string.format("%s ok version=%d vlc=%s", id, VERSION, encode(vlc.misc.version())))
  end
  local command = commands[name]
  if not command then return send(fd, id .. " err unknown-command") end
  local ok, result = pcall(command, arg)
  if ok then return send(fd, id .. " ok" .. (result and (" " .. result) or "")) end
  return send(fd, id .. " err " .. encode(tostring(result)))
end

local function read(fd, client)
  local data = vlc.net.recv(fd, 2048)
  if not data then return false end
  client.buffer = client.buffer .. data
  while true do
    local line, rest = client.buffer:match("^([^\n]*)\n(.*)$")
    if not line then break end
    client.buffer = rest
    if not handle(fd, client, line) then return false end
  end
  return #client.buffer <= MAX_LINE
end

if not port or type(password) ~= "string" or #password < 32 then
  vlc.msg.err("[watchparty] must be started by the VLC Watch Party app")
  return
end

local listener = vlc.net.listen_tcp("127.0.0.1", port)
local listen_fds = { listener:fds() }
log("ready")

while true do
  local fds = {}
  for _, fd in ipairs(listen_fds) do fds[fd] = vlc.net.POLLIN end
  for fd in pairs(clients) do fds[fd] = vlc.net.POLLIN end

  -- Sleeps until there is work. Raises an error, ending the script, when VLC quits.
  vlc.net.poll(fds)

  for _, fd in ipairs(listen_fds) do
    if fds[fd] ~= 0 then
      local new = listener:accept()
      if new and new >= 0 then
        local count = 0
        for _ in pairs(clients) do count = count + 1 end
        if count < MAX_CLIENTS then
          clients[new] = { buffer = "", authed = false }
        else
          vlc.net.close(new)
        end
      end
    end
    fds[fd] = nil
  end
  for fd, events in pairs(fds) do
    if events ~= 0 and clients[fd] and not read(fd, clients[fd]) then drop(fd) end
  end
end
