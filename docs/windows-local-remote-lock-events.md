# Windows local remote-lock events

Optional integration for local automation. Create the service data directory's
lock-events subdirectory (normally C:\ProgramData\UDPHole\lock-events);
grant the controlled-side GDesk host write access and automation read access.
Without the opt-in directory GDesk does not create any event files.

At an explicit remote auto-lock or a remote Win+L request, GDesk publishes
remote-lock-<Windows session ID>.json immediately before the request.
A failed synchronous request removes its event. Existing privacy behavior and
physical local emergency exits are unchanged.

Fields: version (1), session_id, utc_ms (Unix UTC milliseconds), uptime_ms
(GetTickCount64 milliseconds), id (unique request ID) and source
(disconnect or remote_shortcut). Use only in an actual OS session-lock event,
verify its session, fresh wall-clock and monotonic time, and consume each ID
once. The file reports intent, not guaranteed OS lock success. Arbitrary
remote mouse-click Start-menu lock, scripts or unrelated apps are not attributed
by this interface. Do not use it as a security/authentication boundary.

No resident monitoring, key logging, pointer observation, or network upload.
