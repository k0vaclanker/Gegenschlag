#!/usr/bin/env python3
"""Validate saved-session post-match smoothing on a real local demo GSI stream.

Spawns the engine with a temporary data directory, ingests a demo_to_gsi JSONL
stream through the loopback listener, then calls session.smooth (both the
default side and explicit CT/T when available) and session.replay twice to
verify deterministic smoothing/replay. Offline/local-only; streams/reports
contain real IDs and must stay under gitignored eval/.

Usage:
  python3 scripts/economy-foundation/validate_real_session_smooth.py \
    --stream eval/demo-gsi/streams/nuke.jsonl \
    --engine target/release/gegenschlag-engine \
    --out eval/economy-foundation/real_session_smooth_report.json
"""
import argparse
import http.client
import json
import os
import queue
import subprocess
import sys
import tempfile
import threading
import time


class Client:
    def __init__(self, proc):
        self.proc = proc
        self.lines = queue.Queue()
        self.stderr = []
        self.next_id = 1
        threading.Thread(target=self._stdout, daemon=True).start()
        threading.Thread(target=self._stderr, daemon=True).start()

    def _stdout(self):
        for line in self.proc.stdout:
            line = line.strip()
            if line:
                try:
                    self.lines.put(json.loads(line))
                except Exception as exc:
                    self.lines.put({"event": "parse_error", "params": {"error": str(exc)}})

    def _stderr(self):
        for line in self.proc.stderr:
            self.stderr.append(line.rstrip())
            if len(self.stderr) > 60:
                self.stderr.pop(0)

    def send(self, method, params=None, timeout=180.0):
        rid = self.next_id
        self.next_id += 1
        req = {"id": rid, "method": method}
        if params is not None:
            req["params"] = params
        self.proc.stdin.write(json.dumps(req) + "\n")
        self.proc.stdin.flush()
        deadline = time.time() + timeout
        while True:
            remaining = deadline - time.time()
            if remaining <= 0:
                raise TimeoutError(f"timeout waiting for {method}")
            try:
                msg = self.lines.get(timeout=remaining)
            except queue.Empty:
                raise TimeoutError(f"timeout waiting for {method}")
            if msg.get("id") == rid:
                return msg


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stream", required=True)
    ap.add_argument("--engine", default="target/release/gegenschlag-engine")
    ap.add_argument("--out", default="eval/economy-foundation/real_session_smooth_report.json")
    ap.add_argument("--chunk", type=int, default=128)
    ap.add_argument("--timeout", type=float, default=300.0)
    args = ap.parse_args()
    if not os.path.isfile(args.engine):
        sys.exit(f"engine not found: {args.engine}")
    payloads = [line.strip() for line in open(args.stream, encoding="utf-8") if line.strip()]
    if not payloads:
        sys.exit("empty stream")
    tmpdir = tempfile.mkdtemp(prefix="gegenschlag-session-smooth-")
    proc = subprocess.Popen(
        [args.engine, "--stdio", "--no-auth", "--port", "0", "--data-dir", tmpdir],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    client = Client(proc)
    try:
        hello = client.send("hello", {"client": "session-smooth-validator", "clientVersion": "1"})
        if not hello.get("ok"):
            raise RuntimeError(f"hello failed: {hello}")
        status = client.send("gsi.status", {})["result"]
        port = status["port"]
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=20)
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
                    raise TimeoutError(f"processed {st.get('payloadCount')} of {posted}")
                time.sleep(0.02)
        sessions = client.send("session.list", {})["result"]["sessions"]
        if not sessions:
            raise RuntimeError("no session created")
        sid = next((s["sessionId"] for s in sessions if s["payloadCount"] == len(payloads)), sessions[0]["sessionId"])

        def summarize(result):
            return {
                "ok": True,
                "side": result.get("side"),
                "postMatch": result.get("postMatch"),
                "causal": result.get("causal"),
                "deterministic": result.get("deterministic"),
                "method": result.get("method"),
                "version": result.get("version"),
                "playerMode": result.get("playerMode"),
                "exactPlayerCaps": result.get("exactPlayerCaps"),
                "knownPlayers": result.get("knownPlayers"),
                "unknownSlots": result.get("unknownSlots"),
                "distinctKnownPlayers": result.get("distinctKnownPlayers"),
                "roundCount": len(result.get("rounds") or []),
                "availableRounds": result.get("availableRounds"),
                "segmentCount": len(result.get("segments") or []),
                "segments": [
                    {
                        "fromRound": s.get("fromRound"),
                        "toRound": s.get("toRound"),
                        "roundCount": s.get("roundCount"),
                        "playerMode": s.get("playerMode"),
                        "knownPlayers": s.get("knownPlayers"),
                        "unknownSlots": s.get("unknownSlots"),
                        "method": s.get("method"),
                    }
                    for s in (result.get("segments") or [])
                ],
                "causalPriorSource": result.get("causalPriorSource"),
                "evidence": result.get("evidence"),
                "unknownCount": len(result.get("unknowns") or []),
                "assumptionCount": len(result.get("assumptions") or []),
                "latestRound": (result.get("rounds") or [])[-1] if result.get("rounds") else None,
            }

        attempts = [{"name": "defaultSubject", "params": {"sessionId": sid, "config": {"playerParticles": 64, "playerTrajectories": 64}}}]
        for side in ("CT", "T"):
            attempts.append(
                {
                    "name": f"side_{side}",
                    "params": {"sessionId": sid, "side": side, "config": {"playerParticles": 64, "playerTrajectories": 64}},
                }
            )
        smooth_reports = {}
        for attempt in attempts:
            first = client.send("session.smooth", attempt["params"])
            if not first.get("ok"):
                smooth_reports[attempt["name"]] = {"ok": False, "error": first.get("error")}
                continue
            second = client.send("session.smooth", attempt["params"])
            deterministic = first["result"] == (second.get("result") if second.get("ok") else None)
            report = summarize(first["result"])
            report["repeatDeterministic"] = deterministic
            smooth_reports[attempt["name"]] = report

        replay1 = client.send("session.replay", {"sessionId": sid})
        replay2 = client.send("session.replay", {"sessionId": sid})
        summary = replay1.get("result", {}).get("postMatchSmoothing", {}) if replay1.get("ok") else {}
        report = {
            "stream": args.stream,
            "engine": args.engine,
            "payloadsPosted": len(payloads),
            "sessionId": sid,
            "sessionSmooth": smooth_reports,
            "replaySmoothing": {
                "available": summary.get("available"),
                "method": summary.get("method"),
                "playerMode": summary.get("playerMode"),
                "roundCount": summary.get("roundCount"),
                "unknownCount": summary.get("unknownCount"),
                "repeatDeterministic": replay1.get("result") == (replay2.get("result") if replay2.get("ok") else None),
            },
            "stderrTail": client.stderr[-5:],
        }
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")
        print(json.dumps(report, indent=2)[:4000])
    finally:
        try:
            client.send("shutdown", {})
        except Exception:
            pass
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()


if __name__ == "__main__":
    main()
