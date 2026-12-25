#!/usr/bin/env python3
"""Real OBS display-capture smoke test for the Gegenschlag sidecar.

Drives the real `gegenschlag-engine` binary over NDJSON against a locally
installed OBS Studio (managed mode, isolated config under the temp data dir),
posts the synthetic `live_player.json` GSI fixture with auth, captures a timed +
manual frame, verifies manifest/correlation/replay/status and cleans up.

No secrets are printed; the OBS WebSocket password is generated per run and the
GSI token is read from the local data dir only for the loopback POST. Screenshots
are written only when `--save-frame` is passed (never commit game frames).

Requires an X11 desktop display (`DISPLAY`) and an installed OBS (33.0.3 pinned
target; newer/older OBS versions are accepted with an `OBS_VERSION_UNEXPECTED`
warning, e.g. apt OBS 32.1.0 on the dev host).
"""

import argparse
import base64
import hashlib
import json
import os
import pathlib
import secrets
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

REPO = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_ENGINE = REPO / "target" / "release" / "gegenschlag-engine"
FIXTURE = REPO / "fixtures" / "gsi" / "live_player.json"


def parse_args():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--engine", default=str(DEFAULT_ENGINE))
    p.add_argument("--obs-exe", default="/usr/bin/obs")
    p.add_argument("--obs-port", type=int, default=4460)
    p.add_argument("--display-index", type=int, default=0)
    p.add_argument("--interval-ms", type=int, default=1000)
    p.add_argument("--max-frames", type=int, default=5)
    p.add_argument("--image-format", default="jpg", choices=["jpg", "jpeg", "png"])
    p.add_argument("--image-width", type=int, default=0, help="0 = full source resolution")
    p.add_argument("--quality", type=int, default=85)
    p.add_argument("--skew-tolerance-ms", type=int, default=500)
    p.add_argument("--allow-hlae-guard-off", action="store_true")
    p.add_argument("--save-frame", default=None, help="optional path to write the manual frame (do not commit)")
    p.add_argument("--keep-data-dir", action="store_true")
    p.add_argument("--timeout", type=float, default=60.0)
    return p.parse_args()


def image_dims(fmt, data):
    fmt = fmt.lower()
    if fmt == "png" and len(data) >= 24 and data[:8] == b"\x89PNG\r\n\x1a\n" and data[12:16] == b"IHDR":
        return struct.unpack(">II", data[16:24])
    if fmt in ("jpg", "jpeg") and len(data) > 4 and data[:2] == b"\xff\xd8":
        i = 2
        while i < len(data):
            if data[i] != 0xFF:
                i += 1
                continue
            while i < len(data) and data[i] == 0xFF:
                i += 1
            if i >= len(data):
                break
            marker = data[i]
            i += 1
            if marker in (0xD8, 0x01) or 0xD0 <= marker <= 0xD7:
                continue
            if marker in (0xD9, 0xDA) or i + 2 > len(data):
                break
            seglen = struct.unpack(">H", data[i : i + 2])[0]
            if seglen < 2:
                break
            if marker in (0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF):
                if i + 7 > len(data):
                    break
                h, w = struct.unpack(">HH", data[i + 3 : i + 7])
                return w, h
            if i + seglen > len(data):
                break
            i += seglen
    return None


def ffmpeg_stats(path):
    """Return (y_min, y_avg, y_max) using ffmpeg signalstats when available."""
    try:
        proc = subprocess.run(
            ["ffmpeg", "-v", "error", "-i", str(path), "-vf", "signalstats,metadata=print:file=-", "-f", "null", "-"],
            capture_output=True, text=True, timeout=20, check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    stats = {}
    for line in proc.stdout.splitlines():
        if "signalstats." in line and "=" in line:
            key, _, value = line.strip().split("lavfi.", 1)[1].partition("=")
            try:
                stats[key] = float(value)
            except ValueError:
                pass
    if "signalstats.YMIN" in stats and "signalstats.YAVG" in stats and "signalstats.YMAX" in stats:
        return stats["signalstats.YMIN"], stats["signalstats.YAVG"], stats["signalstats.YMAX"]
    return None


class Engine:
    def __init__(self, binary, data_dir, env):
        self.proc = subprocess.Popen(
            [str(binary), "--stdio", "--data-dir", str(data_dir), "--port", "0"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, bufsize=1, env=env,
        )
        self.next_id = 1
        self.events = []
        self.all_messages = []

    def send(self, method, params=None, timeout=30):
        rid = self.next_id
        self.next_id += 1
        self.proc.stdin.write(json.dumps({"id": rid, "method": method, "params": params or {}}) + "\n")
        self.proc.stdin.flush()
        deadline = time.time() + timeout
        while time.time() < deadline:
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError(f"engine closed during {method}: {self.proc.stderr.read()[-2000:]}")
            obj = json.loads(line)
            self.all_messages.append(obj)
            if obj.get("id") == rid:
                return obj
            self.events.append(obj)
        raise TimeoutError(f"timeout waiting for {method}")

    def wait_event(self, name, timeout=5.0, predicate=None):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for idx, ev in enumerate(self.events):
                if ev.get("event") == name and (predicate is None or predicate(ev.get("params", {}))):
                    return self.events.pop(idx)
            # Poll with a cheap status call to keep reading stdout.
            self.send("capture.status", timeout=2)
        return None

    def finish(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        try:
            self.proc.wait(timeout=10)
        except Exception:
            self.proc.kill()
            self.proc.wait(timeout=5)
        stderr = self.proc.stderr.read() if self.proc.stderr else ""
        return self.proc.returncode, stderr


def post_json(port, body):
    data = json.dumps(body).encode()
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/", data=data,
        headers={"Content-Type": "application/json"}, method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return resp.status
    except urllib.error.HTTPError as err:
        return err.code


def main():
    args = parse_args()
    engine_bin = pathlib.Path(args.engine)
    if not engine_bin.is_file():
        print(f"engine binary not found: {engine_bin}", file=sys.stderr)
        return 2
    if not os.environ.get("DISPLAY"):
        print("DISPLAY is not set; an X11 desktop session is required", file=sys.stderr)
        return 2
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="gg-obs-real-"))
    data_dir = tmp / "data"
    cfg_dir = tmp / "cfg"
    cfg_dir.mkdir(parents=True)
    password = "gg-" + secrets.token_hex(16)
    env = os.environ.copy()
    env["DISPLAY"] = os.environ["DISPLAY"]
    engine = None
    ok = True
    summary = {}
    try:
        engine = Engine(engine_bin, data_dir, env)
        assert engine.send("hello", {"client": "obs-real-smoke", "clientVersion": "1"})["ok"]
        gsi = engine.send("gsi.configure", {"cfgDir": str(cfg_dir)})
        assert gsi["ok"], f"gsi.configure failed: {gsi}"
        gsi_port = gsi["result"]["port"]
        token = json.loads((data_dir / "gsi.json").read_text())["token"]
        payload = json.loads(FIXTURE.read_text())
        payload["auth"] = {"token": token}
        status_code = post_json(gsi_port, payload)
        assert status_code == 200, f"GSI POST status {status_code}"
        snap = None
        deadline = time.time() + 5
        while time.time() < deadline:
            state = engine.send("economy.getState")
            if state.get("result"):
                snap = state["result"]
                break
            time.sleep(0.1)
        assert snap is not None, "no GSI snapshot after fixture POST"
        session_id = snap["sessionId"]
        summary["sessionId"] = session_id

        preflight = engine.send("capture.preflight")
        assert preflight["ok"], preflight
        pf = preflight["result"]
        summary["guard"] = {"cleanGame": pf["cleanGame"], "hlaeDetected": pf["hlaeDetected"], "method": pf["method"]}
        if pf["hlaeDetected"] and not args.allow_hlae_guard_off:
            raise RuntimeError("clean-game preflight detected HLAE; close HLAE and rerun")

        configured = engine.send("capture.configure", {
            "launchMode": "managed",
            "obsExecutable": args.obs_exe,
            "obsWebSocketPort": args.obs_port,
            "webSocketPassword": password,
            "displayIndex": args.display_index,
            "intervalMs": args.interval_ms,
            "captureOnTransitions": False,
            "imageFormat": args.image_format,
            "imageWidth": args.image_width,
            "imageCompressionQuality": args.quality,
            "maxFrames": args.max_frames,
            "skewToleranceMs": args.skew_tolerance_ms,
            "requireCleanGame": not args.allow_hlae_guard_off,
            "startTimeoutMs": 45000,
        })
        assert configured["ok"], f"capture.configure failed: {configured}"
        assert password not in json.dumps(configured), "password leaked in configure response"

        started = engine.send("capture.start", timeout=args.timeout)
        assert started["ok"], f"capture.start failed: {started}"
        st = started["result"]
        assert st["running"] and st["connected"], f"capture not running: {st}"
        summary["obsVersion"] = st["obsVersion"]
        summary["obsWebSocketVersion"] = st["obsWebSocketVersion"]
        summary["sourceKind"] = st["sourceKind"]
        summary["displaySelected"] = st.get("displaySelected")
        summary["warnings"] = [w["code"] for w in st.get("warnings", [])]

        # Wait for at least one timed frame, then take a manual screenshot.
        timed = engine.wait_event("capture.frame", timeout=max(3.0, args.interval_ms / 1000.0 * 3), predicate=lambda p: p.get("trigger") == "timed")
        assert timed is not None, "no timed capture.frame event observed"
        manual = engine.send("capture.screenshot", timeout=30)
        assert manual["ok"], f"capture.screenshot failed: {manual}"
        frame = manual["result"]
        summary["frame"] = {
            "frameId": frame["frameId"],
            "trigger": frame["trigger"],
            "width": frame["width"],
            "height": frame["height"],
            "bytes": frame["bytes"],
            "capturedAtMs": frame["capturedAtMs"],
            "requestLatencyMs": frame["requestLatencyMs"],
            "sourceKind": frame["sourceKind"],
            "correlation": {
                "payloadSeq": frame["correlation"]["payloadSeq"],
                "deltaMs": frame["correlation"]["deltaMs"],
                "skewToleranceMs": frame["correlation"]["skewToleranceMs"],
                "withinTolerance": frame["correlation"]["withinTolerance"],
                "matchQuality": frame["correlation"]["matchQuality"],
            },
        }
        assert frame["width"] > 0 and frame["height"] > 0, "invalid frame dimensions"
        assert frame["correlation"]["payloadSeq"] == 1, f"unexpected correlation: {frame['correlation']}"
        assert frame["correlation"]["deltaMs"] is not None
        frames = engine.send("capture.frames")
        assert frames["ok"] and frames["result"]["count"] >= 2, frames
        fid = frame["frameId"]
        got = engine.send("capture.frame.get", {"sessionId": session_id, "frameId": fid, "includeImage": True})
        assert got["ok"], got
        img = got["result"]["imageData"]
        assert img.startswith("data:image/"), "missing image data URI"
        raw = base64.b64decode(img.split(",", 1)[1])
        assert len(raw) == frame["bytes"], f"image size mismatch: {len(raw)} vs {frame['bytes']}"
        dims = image_dims(frame["format"], raw)
        assert dims == (frame["width"], frame["height"]), f"dimension mismatch: {dims}"
        summary["sha256"] = hashlib.sha256(raw).hexdigest()
        summary["savedFrame"] = None
        if args.save_frame:
            out = pathlib.Path(args.save_frame)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_bytes(raw)
            summary["savedFrame"] = str(out)
            stats = ffmpeg_stats(out)
            if stats:
                ymin, yavg, ymax = stats
                summary["luma"] = {"min": ymin, "avg": round(yavg, 2), "max": ymax}
                assert ymax > ymin, "captured frame appears blank (luma range is zero)"
        replay = engine.send("session.replay", {"sessionId": session_id})
        assert replay["ok"], replay
        summary["replayCaptureFrames"] = len(replay["result"].get("captureFrames", []))
        assert summary["replayCaptureFrames"] >= 2, "session.replay missing captureFrames"
        assert password not in json.dumps(replay), "password leaked in replay"

        final_status = engine.send("capture.status")
        assert final_status["ok"], final_status
        summary["statusState"] = final_status["result"]["state"]
        summary["framesCaptured"] = final_status["result"]["framesCaptured"]
        summary["framesEvicted"] = final_status["result"]["framesEvicted"]
        assert final_status["result"]["running"] is True

        stopped = engine.send("capture.stop", timeout=30)
        assert stopped["ok"], stopped
        assert stopped["result"]["state"] == "stopped", stopped["result"]
        assert not stopped["result"]["running"] and not stopped["result"]["connected"]
        summary["stoppedState"] = stopped["result"]["state"]

        shutdown = engine.send("shutdown", timeout=10)
        assert shutdown["ok"], shutdown
        code, stderr = engine.finish()
        all_messages = json.dumps(engine.all_messages)
        engine = None
        assert code == 0, f"engine exit code {code}: {stderr[-1000:]}"
        assert password not in stderr, "password leaked to stderr"
        assert token not in stderr, "GSI token leaked to stderr"
        assert password not in all_messages, "password leaked in stdout protocol"
        assert token not in all_messages, "GSI token leaked in stdout protocol"
        print(json.dumps({"ok": True, "summary": summary}, indent=2))
    except Exception as exc:
        ok = False
        print(f"REAL SMOKE FAILED: {exc}", file=sys.stderr)
    finally:
        if engine is not None:
            try:
                engine.send("capture.stop", timeout=10)
            except Exception:
                pass
            try:
                engine.send("shutdown", timeout=5)
            except Exception:
                pass
            try:
                engine.finish()
            except Exception:
                pass
        if not args.keep_data_dir:
            shutil.rmtree(tmp, ignore_errors=True)
        else:
            print(f"kept data dir: {tmp}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
