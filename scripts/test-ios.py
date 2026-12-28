#!/usr/bin/env python3
"""Start a private mock daemon and exercise the app in an iOS simulator."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def main():
    destination = sys.argv[1] if len(sys.argv) > 1 else "platform=iOS Simulator,name=iPhone 17 Pro"
    if not destination.startswith("platform=iOS Simulator,"):
        sys.exit("Select an iOS Simulator destination.")
    subprocess.run(["cargo", "build", "--locked"], cwd=ROOT / "server", check=True)
    target = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--no-deps"], cwd=ROOT / "server"
    ))["target_directory"]
    binary = Path(target) / "debug/bambu-monitor"
    with tempfile.TemporaryDirectory() as folder:
        env = dict(os.environ)
        for key in ("BAMBU_API_TOKEN", "BAMBU_API_TOKEN_FILE", "BAMBU_ACCESS_CODE", "BAMBU_ACCESS_CODE_FILE"):
            env.pop(key, None)
        proc = subprocess.Popen(
            [binary, "--mock-printer", "--listen", "127.0.0.1:0", "--mock-interval-ms", "350"],
            cwd=folder, env=env, stdout=subprocess.PIPE, text=True
        )
        try:
            for line in proc.stdout:
                fields = json.loads(line)["fields"]
                if "listen" in fields:
                    (Path(folder) / "address").write_text("http://" + fields["listen"])
                    break
            else:
                sys.exit("The mock server did not start.")
            env["TEST_RUNNER_MONITOR_TEST_DIRECTORY"] = folder
            subprocess.run([
                "xcodebuild", "-project", "ios/BambuMonitor.xcodeproj", "-scheme", "BambuMonitor",
                "-destination", destination, "-parallel-testing-enabled", "NO",
                "MONITOR_BUNDLE_ID=org.example.BambuMonitor.Smoke", "test",
            ], cwd=ROOT, env=env, check=True)
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=8)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


if __name__ == "__main__":
    main()
