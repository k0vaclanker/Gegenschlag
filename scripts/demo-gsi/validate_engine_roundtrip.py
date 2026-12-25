#!/usr/bin/env python3
"""End-to-end validation of a generated GSI JSONL stream through the real
gegenschlag-engine listener, persistence, derivation and replay pipeline.

Spawns the engine with --no-auth/--port 0, POSTs payloads to its loopback GSI
listener in bounded chunks (so the 256-slot queue cannot drop), waits until
every payload is processed, then calls session.list / session.replay and checks
counts, recorded rounds and deterministic replay.

Usage:
  python3 scripts/demo-gsi/validate_engine_roundtrip.py \
      --stream eval/demo-gsi/x.jsonl --summary eval/demo-gsi/x.summary.json \
      [--engine target/debug/gegenschlag-engine] [--report eval/demo-gsi/x.validation.json]
"""
import argparse
import http.client
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time


class EngineClient:
    def __init__(self, proc):
        self.proc = proc
        self.lines = queue.Queue()
        self.stderr = []
        self.next_id = 1
        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._read_stderr, daemon=True).start()

    def _read_stdout(self):
        for line in self.proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                self.lines.put(json.loads(line))
            except Exception as exc:
                self.lines.put({"_parse_error": str(exc), "_line": line[:500]})

    def _read_stderr(self):
        for line in self.proc.stderr:
            self.stderr.append(line.rstrip())
            if len(self.stderr) > 100:
                self.stderr.pop(0)

    def send(self, method, params=None, timeout=120.0):
        req_id = self.next_id
        self.next_id += 1
        req = {"id": req_id, "method": method}
        if params is not None:
            req["params"] = params
        self.proc.stdin.write(json.dumps(req) + "\n")
        self.proc.stdin.flush()
        deadline = time.time() + timeout
        while True:
            remaining = deadline - time.time()
            if remaining <= 0:
                raise TimeoutError(f"timed out waiting for {method} (id {req_id})")
            try:
                msg = self.lines.get(timeout=remaining)
            except queue.Empty:
                raise TimeoutError(f"timed out waiting for {method} (id {req_id})")
            if msg.get("id") == req_id:
                return msg


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stream", required=True)
    ap.add_argument("--summary")
    ap.add_argument("--engine", default=None)
    ap.add_argument("--report")
    ap.add_argument("--max-payloads", type=int, default=0)
    ap.add_argument("--chunk", type=int, default=128)
    ap.add_argument("--timeout", type=float, default=300.0)
    args = ap.parse_args()

    repo = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    engine = args.engine or os.environ.get("GEGENSCHLAG_ENGINE_BIN")
    if not engine:
        for cand in ("target/debug/gegenschlag-engine", "target/release/gegenschlag-engine"):
            p = os.path.join(repo, cand)
            if os.path.isfile(p) and os.access(p, os.X_OK):
                engine = p
                break
    if not engine or not os.path.isfile(engine):
        sys.exit("engine binary not found; build with `cargo build --locked -p gegenschlag-engine` or pass --engine")

    payloads = []
    with open(args.stream, "r", encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line:
                payloads.append(line)
                if args.max_payloads and len(payloads) >= args.max_payloads:
                    break
    if not payloads:
        sys.exit("stream has no payloads")

    summary = None
    if args.summary and os.path.isfile(args.summary):
        with open(args.summary, "r", encoding="utf-8") as fh:
            summary = json.load(fh)

    tmpdir = tempfile.mkdtemp(prefix="gegenschlag-validate-")
    proc = subprocess.Popen(
        [engine, "--stdio", "--no-auth", "--port", "0", "--data-dir", tmpdir],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    client = EngineClient(proc)
    try:
        hello = client.send("hello", {"client": "demo-gsi-validator", "clientVersion": "1"})
        if not hello.get("ok"):
            raise RuntimeError(f"hello failed: {hello}")
        status = client.send("gsi.status", {})
        port = status["result"]["port"]
        if not port:
            raise RuntimeError(f"no bound port: {status}")

        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
        t0 = time.time()
        posted = 0
        while posted < len(payloads):
            chunk = payloads[posted : posted + args.chunk]
            for offset, line in enumerate(chunk):
                body = line.encode("utf-8")
                last_err = None
                for _ in range(3):
                    try:
                        conn.request("POST", "/", body=body, headers={"Content-Type": "application/json"})
                        resp = conn.getresponse()
                        data = resp.read()
                        if resp.status != 200:
                            raise RuntimeError(f"payload {posted + offset}: HTTP {resp.status} {data!r}")
                        last_err = None
                        break
                    except Exception as exc:
                        last_err = exc
                        conn.close()
                        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
                if last_err:
                    raise last_err
            posted += len(chunk)
            deadline = time.time() + args.timeout
            while True:
                st = client.send("gsi.status", {})["result"]
                if st.get("payloadCount", 0) >= posted:
                    break
                if time.time() > deadline:
                    raise TimeoutError(
                        f"engine processed {st.get('payloadCount')} of {posted} posted payloads"
                    )
                time.sleep(0.02)
        post_elapsed = time.time() - t0

        sessions_resp = client.send("session.list", {})
        sessions = sessions_resp["result"]["sessions"]
        if not sessions:
            raise RuntimeError("no session created")
        session_id = next(
            (s["sessionId"] for s in sessions if s["payloadCount"] == len(payloads)),
            sessions[0]["sessionId"],
        )
        replay1 = client.send("session.replay", {"sessionId": session_id})
        if not replay1.get("ok"):
            raise RuntimeError(f"replay failed: {replay1}")
        replay2 = client.send("session.replay", {"sessionId": session_id})
        r1 = replay1["result"]
        r2 = replay2["result"]
        deterministic = (
            r1["frames"] == r2["frames"]
            and r1["events"] == r2["events"]
            and r1["snapshot"]["projection"]["ledger"] == r2["snapshot"]["projection"]["ledger"]
        )
        event_types = {}
        for ev in r1["events"]:
            t = ev.get("type")
            event_types[t] = event_types.get(t, 0) + 1
        recorded_events = event_types.get("round.recorded", 0)
        ledger = r1["snapshot"]["projection"]["ledger"]
        warnings = r1["snapshot"].get("warnings", [])
        skipped = [w for w in warnings if w.get("code") == "REPLAY_PAYLOAD_SKIPPED"]
        recon_entries = [e for e in ledger if isinstance(e.get("reconciliation"), dict)]
        recon_nonzero = [
            e
            for e in recon_entries
            if ((e.get("reconciliation", {}).get("difference") or {}).get("value")) not in (0, None)
        ]
        local_ledger = [e for e in ledger if e.get("players")]
        local_deltas = []
        for e in local_ledger:
            players = e.get("players") or []
            if not players:
                continue
            p0 = players[0]
            local_deltas.append(
                {
                    "round": e.get("round"),
                    "estimatedIncome": (p0.get("estimatedIncome") or {}).get("value"),
                    "observedMoneyDelta": (p0.get("observedMoneyDelta") or {}).get("value"),
                    "reconciliationDiff": (
                        ((p0.get("reconciliation") or {}).get("difference") or {}).get("value")
                    ),
                }
            )
        report = {
            "stream": args.stream,
            "engine": engine,
            "payloadsPosted": len(payloads),
            "enginePayloadCount": st.get("payloadCount"),
            "postSeconds": round(post_elapsed, 2),
            "sessions": len(sessions),
            "sessionId": session_id,
            "frames": len(r1["frames"]),
            "events": len(r1["events"]),
            "eventTypes": event_types,
            "roundsRecorded": recorded_events,
            "ledgerEntries": len(ledger),
            "ledgerRounds": [e.get("round") for e in ledger],
            "snapshotLocal": {
                "steamId": r1["snapshot"]["localPlayer"]["steamId"]["value"],
                "side": r1["snapshot"]["localPlayer"]["side"]["value"],
                "activity": (r1["snapshot"]["localPlayer"].get("activity") or {}).get("value"),
                "map": r1["snapshot"]["match"]["map"]["value"],
                "round": r1["snapshot"]["match"]["round"]["value"],
                "roundPhase": r1["snapshot"]["match"]["roundPhase"]["value"],
                "mapPhase": r1["snapshot"]["match"]["phase"]["value"],
            },
            "deterministicReplay": deterministic,
            "skippedReplayPayloads": len(skipped),
            "reconciliationEntries": len(recon_entries),
            "reconciliationNonZero": len(recon_nonzero),
            "reconciliationSample": [
                {
                    "round": e.get("round"),
                    "difference": ((e.get("reconciliation") or {}).get("difference") or {}).get("value"),
                }
                for e in recon_nonzero[:5]
            ],
            "ledgerLocalSample": local_deltas[:5],
            "warnings": warnings[:20],
            "summaryRounds": summary.get("counts", {}).get("rounds") if summary else None,
            "spectatingFrames": sum(1 for f in r1["frames"] if f.get("localWatching")),
            "sampleFrame": r1["frames"][0] if r1["frames"] else None,
            "stderrTail": client.stderr[-5:],
        }
        report["ok"] = bool(
            len(r1["frames"]) == len(payloads)
            and len(r1["events"]) > 0
            and deterministic
            and len(skipped) == 0
            and st.get("payloadCount") == len(payloads)
            and (summary is None or recorded_events == summary["counts"]["rounds"])
        )
        if args.report:
            with open(args.report, "w", encoding="utf-8") as fh:
                json.dump(report, fh, indent=2)
                fh.write("\n")
        print(json.dumps(report, indent=2))
        client.send("shutdown", {}, timeout=10)
        proc.stdin.close()
        proc.wait(timeout=10)
        sys.exit(0 if report["ok"] else 1)
    finally:
        if proc.poll() is None:
            proc.kill()
        shutil.rmtree(tmpdir, ignore_errors=True)


if __name__ == "__main__":
    main()
