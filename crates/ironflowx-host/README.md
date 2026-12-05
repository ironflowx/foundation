# ironflowx-host

An opt-in host for an embedded engine over HTTP. Pass an open engine, a bound TCP listener, an
Axum router, route mount prefixes and a drain deadline to `serve`. The handle can request a
drain and wait for close. `serve` also runs the engine's timer driver, which fires run and step
timeouts with no request, and ends it at the drain. The host still selects how to open the engine, configure logging,
and react to signals or ledger faults.

`EngineReadiness` and `Logged<O>` are also available for hosts that own their HTTP transport.
