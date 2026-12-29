# Desktop local operational history

GDesk records key activity locally in JSON Lines, one UTF-8 object per line.
The timestamp in each record is ISO 8601 UTC (a trailing Z), with milliseconds.
The following locations use the existing application data directories:

- Windows desktop UI and user-context worker: %APPDATA%/UDPHole/client.log
- Windows system-controlled host: %ProgramData%/UDPHole/service.log
- macOS: ~/Library/Application Support/UDPHole/client.log
- UDPHOLE_HOME, if explicitly set, overrides the data directory as before.

Each active log is capped at 1 MiB and has two rotating backups (.1 and .2).
That is at most 3 MiB per log set written by GDesk, plus a tiny lock file.
Prior service.log text is rotated intact once during migration. The log
writer is best effort: an unwritable directory or busy cross-process lock
never prevents the session or operation from succeeding.

Fields include time, side (controller, host, host_worker or client),
category, event, result, a non-secret correlation id, and known peer
display name when suitable. Depending on the event, the record adds
duration, route family, transfer bytes, item count or numeric ports.
An example:

    {"time":"2026-12-29T04:16:00.123Z","side":"controller","category":"desktop","event":"connect","result":"success","session":"ab12cd34ef56ab78","peer":"Notebook","route":"lan"}

Normal records include coordination online/offline, connection attempt,
successful authenticated connection, explicit/abnormal disconnection,
file upload/download, directory creation, rename/delete, terminal tab
opening/closing, port rule start/stop/delete and authorization/revocation.
A Windows service logs session lifetime in service.log; its authenticated
user-context tools worker logs operation events in the interactive user's
client.log, which does not grant the worker extra access. Worker correlation
ids are local and independent of the service session id.

No terminal inputs or output, clipboard data, file contents or paths,
socket address, identity keys, authorization codes or arbitrary exception
messages are written to the operational history. No packets, frames, chunks,
keypresses or output lines are logged. Known device names are bounded and
validated. Existing on-screen diagnostic notes now have timestamps; explicit
--diagnostic retains its separate troubleshooting log, not the operational
history. These files are local troubleshooting aids, not an immutable audit
or security boundary.
