# Runbook: a slow request

A server answers late, and it matters which part of a request took the time.
With `TONDO_DIAGNOSTICS=1`, or in a session, a program answers what it serves.

```tondo file=server.to
import std.http
import std.time

fn lookup() {
    time.sleep(time.milliseconds(300))
}

fn main(): !http.HttpError {
    var app = http.App()
    app.get("/slow", () {
        lookup()
        "done"
    })
    app.listen(<port>)?
}
```

```mcp
run_start {"path": "server.to", "wait": 2}
blocked {"program": "<pid>"}
```

```sh
curl -s --retry 10 --retry-connrefused http://127.0.0.1:<port>/slow
```

`requests` gives those in flight and the last served, with what each took and
what it did: the tasks it went through and what it waited for.

```mcp
requests {"program": "<pid>"}
=> /slow
```

`app.accessLog()` in the program writes a line for each request with the time
it took, `GET /slow 200 300.183ms`, to see which ones are slow before following one.
`logpoint` with `request` follows one kind of request on a line, without stopping
anything; `dump_trend` says which kinds grow slower over the dumps of a directory.
A dump taken while a request is slow, with `TONDO_DUMP_WHEN=request=<seconds>`,
has the values of the slow call: `dump_test` with `bench` writes a benchmark of
that call with them, to measure a change against (`runbook-performance`).
A request that does not end is a hang: `runbook-hang`.

```mcp
run_stop {"session": "<session>"}
```
