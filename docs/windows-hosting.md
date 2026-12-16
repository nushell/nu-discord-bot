# Hosting the bot on Windows

The bot is a single executable. It makes **outbound** HTTPS/WebSocket
connections to Discord only, so you don't need to open any inbound ports or
change firewall rules.

> These steps were written for this repository but haven't been run end to end
> on a real host yet. Check each one as you go.

## 1. Build it

In a terminal in the repository:

```powershell
rustup target add wasm32-wasip1   # once
cargo build --release
```

The executable is `target\release\nu-discord-bot.exe`. If you've set
`CARGO_TARGET_DIR`, it's under that directory instead. The Nushell sandbox is
embedded in it, so nothing else needs to be copied.

## 2. Put it in its own folder

```powershell
New-Item -ItemType Directory C:\nu-discord-bot, C:\nu-discord-bot\logs
Copy-Item <path-to>\nu-discord-bot.exe C:\nu-discord-bot\
Copy-Item .env.example C:\nu-discord-bot\.env
notepad C:\nu-discord-bot\.env       # paste your DISCORD_TOKEN
```

Try it once by hand:

```powershell
cd C:\nu-discord-bot
.\nu-discord-bot.exe
```

Wait for `Registered the /nu command.`, try `/nu code: version` in `#nu-bot`
(it shows which Nushell the bot runs), then press Ctrl+C. The log's
`/nu works in ...` line says which channels `/nu` answers in
(`NU_BOT_CHANNELS`).

## 3. Run it under a low-privilege account

The WebAssembly sandbox already keeps user code away from your system. Running
the bot itself with minimal rights adds a second layer, in case there's ever a
bug in the bot or in wasmtime. The built-in **LOCAL SERVICE** account is a
good fit. It has very few rights on the machine, can't read your user
profile, and can still make outbound internet connections.

Give it exactly the access it needs, then lock the token file down:

```powershell
# LOCAL SERVICE: read/execute the folder, write only to logs\
icacls C:\nu-discord-bot /grant "*S-1-5-19:(OI)(CI)RX"
icacls C:\nu-discord-bot\logs /grant "*S-1-5-19:(OI)(CI)M"

# .env: only Administrators, SYSTEM and LOCAL SERVICE can read it
icacls C:\nu-discord-bot\.env /inheritance:r /grant:r "*S-1-5-32-544:F" "*S-1-5-18:F" "*S-1-5-19:R"
```

(`S-1-5-19` is LOCAL SERVICE, `S-1-5-32-544` is Administrators and `S-1-5-18` is
SYSTEM. Using SIDs avoids problems with localized account names.)

## 4. Start it automatically and keep it running

Save this as `C:\nu-discord-bot\run-bot.cmd`. It restarts the bot if it ever
exits (for example, during a network outage) and appends all output to a log:

```bat
@echo off
cd /d "%~dp0"
:loop
echo [%date% %time%] starting >> logs\bot.log
nu-discord-bot.exe >> logs\bot.log 2>&1
echo [%date% %time%] exited with code %errorlevel%, restarting in 15s >> logs\bot.log
ping -n 16 127.0.0.1 > nul
goto loop
```

(`ping` is used as the delay because `timeout` refuses to run without a
console.)

Then register a scheduled task that starts it at boot as LOCAL SERVICE. Run
this in an **elevated** PowerShell:

```powershell
# LOCAL SERVICE's name depends on the Windows display language, so look it
# up from its SID.
$localService = ([System.Security.Principal.SecurityIdentifier]'S-1-5-19').Translate([System.Security.Principal.NTAccount]).Value
$task = @{
    TaskName  = 'nu-discord-bot'
    Action    = New-ScheduledTaskAction -Execute 'C:\nu-discord-bot\run-bot.cmd' -WorkingDirectory 'C:\nu-discord-bot'
    Trigger   = New-ScheduledTaskTrigger -AtStartup
    Principal = New-ScheduledTaskPrincipal -UserId $localService -LogonType ServiceAccount
    # ExecutionTimeLimit 0 = never stop it (the default kills tasks after 3 days)
    Settings  = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -StartWhenAvailable -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
}
Register-ScheduledTask @task

Start-ScheduledTask -TaskName 'nu-discord-bot'      # start it now without rebooting
```

Day-to-day:

```powershell
Get-Content C:\nu-discord-bot\logs\bot.log -Tail 20 -Wait   # watch the log
Stop-ScheduledTask  -TaskName 'nu-discord-bot'               # stop the wrapper...
Get-Process nu-discord-bot | Stop-Process                     # ...and the bot itself
Start-ScheduledTask -TaskName 'nu-discord-bot'
Unregister-ScheduledTask -TaskName 'nu-discord-bot'           # remove it entirely
```

### Updating

Stop the task and the bot process (above), replace `nu-discord-bot.exe`, then
start the task again.

### Alternatives

If you'd rather have a real Windows service (with Services.msc, automatic
restart policies and so on), wrap the executable with a service host such as
[WinSW](https://github.com/winsw/winsw) or [NSSM](https://nssm.cc). Set the
working directory to `C:\nu-discord-bot` so it finds `.env`, and run the
service as `NT AUTHORITY\LocalService`.

## Troubleshooting

| Symptom | Likely cause |
| --- | --- |
| `DISCORD_TOKEN is not set` | `.env` isn't in the working directory, or LOCAL SERVICE can't read it. |
| `/nu` doesn't show up in Discord | Check the log for `Registered the /nu command.` If it's there, reload Discord (Ctrl+R). If the bot was invited without the `applications.commands` scope, invite it again with the URL in the README. |
| `/nu` says "The application did not respond" | The bot isn't running or isn't connected. Check `logs\bot.log`. |
| `/nu` says it only works in `#nu-bot` | It's being used in another channel. Use it in `#nu-bot`, or change `NU_BOT_CHANNELS` in `.env`. |
| `error: NU_BOT_CHANNELS is empty` | Set it to channel names or IDs, or `*` for every channel. |
| Build fails mentioning `wasm32-wasip1` or a missing `std` | Run `rustup target add wasm32-wasip1`. |
| `error: NU_BOT_... is not a valid whole number` (or `is too large`, or `must be from 1 to 10`) | A setting in `.env` has a typo. The bot doesn't fall back to the default; fix the value. |
| `error: a test run failed with these settings` | The limits in `.env` are too tight for anything to run: a memory cap too small, a timeout too short or a table width too narrow. |
