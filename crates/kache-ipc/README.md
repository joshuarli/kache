# kache-ipc

Part of [Kache](https://github.com/joshuarli/kache).

Kache's local endpoint names, synchronous connections, daemon listener binding,
and peer checks.

Endpoints are filesystem sockets. Both sides use the same naming function.
Listener ownership is delegated to `kache-daemon`; the crate retains Kache's
socket-path diagnostics and peer admission checks.

This crate does not load Kache configuration, open its cache, or start a daemon.
Lifecycle control remains backed by `kache-daemon` in the application.

Unix descriptor helpers use one-use datagram tickets. On platforms without
atomic close-on-exec reception, callers hold `descriptors::spawn_guard()` through
child creation. The jobserver scope retains each request's handles and enables
inheritance in the child without changing parent descriptor flags.

Released with Kache under the same version number.
