#!/usr/bin/env python3
"""Lightweight local funding fixture server for executor dry-runs.

Serves repeated funding samples at /funding as JSON objects:
{"funding_bps": <int>, "observed_unix_secs": <unix_ts>}
"""

import argparse
import json
import time
from http.server import BaseHTTPRequestHandler, HTTPServer


class FundingSequenceHandler(BaseHTTPRequestHandler):
    sequence = [12, 12, 5, 20, -1, 18]

    def do_GET(self):
        if self.path != "/funding":
            self.send_response(404)
            self.end_headers()
            self.wfile.write(b"not found")
            return

        idx = getattr(self.server, "request_index", 0)
        value = FundingSequenceHandler.sequence[min(idx, len(FundingSequenceHandler.sequence) - 1)]
        self.server.request_index = idx + 1

        payload = {
            "funding_bps": value,
            "observed_unix_secs": int(time.time()),
        }
        response = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)
        print(f"served sample {idx}: funding_bps={value}")


def parse_args():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=8787)
    parser.add_argument(
        "--sequence",
        default="12,12,5,20,-1,18",
        help="Comma-separated funding samples returned one request at a time",
    )
    return parser.parse_args()


def main():
    args = parse_args()
    if not (1 <= args.port <= 65535):
        raise SystemExit(f"invalid port: {args.port}")
    sequence = [int(v) for v in args.sequence.split(",") if v.strip()]
    if not sequence:
        raise SystemExit("--sequence must contain at least one integer value")
    FundingSequenceHandler.sequence = sequence
    httpd = HTTPServer(("127.0.0.1", args.port), FundingSequenceHandler)
    httpd.request_index = 0
    print(f"serving funding fixture on http://127.0.0.1:{args.port}/funding")
    httpd.serve_forever()


if __name__ == "__main__":
    main()
