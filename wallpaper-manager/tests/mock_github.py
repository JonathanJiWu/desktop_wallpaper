"""A stand-in for GitHub: serves the folders owner/repository/... below a directory.

    python mock_github.py <directory> <port> [seconds to wait before sending a file]

Point the app at it with WALLPAPER_GITHUB_SERVER=http://127.0.0.1:<port>
"""

import hashlib
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(sys.argv[1])
DELAY = float(sys.argv[3]) if len(sys.argv) > 3 else 0


def files(repository):
    return [file for file in sorted(repository.rglob("*")) if file.is_file()]


def tree(repository):
    entries = []
    for file in files(repository):
        content = file.read_bytes()
        sha = hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest()
        path = file.relative_to(repository).as_posix()
        entries.append({"path": path, "mode": "100644", "type": "blob", "sha": sha, "size": len(content)})
    return {"sha": "c0ffee", "tree": entries, "truncated": False}


def search():
    found = []
    for repository in sorted(ROOT.glob("*/*")):
        size = sum(file.stat().st_size for file in files(repository)) // 1024
        name = repository.relative_to(ROOT).as_posix()
        found.append({"full_name": name, "description": f"Wallpapers in {name}", "stargazers_count": len(found) * 1234, "size": size})
    return {"items": found[::-1]}


class GitHub(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        status, content = 404, b'{"message": "Not Found"}'
        match unquote(urlsplit(self.path).path).strip("/").split("/"):
            case ["api", "search", "repositories"]:
                status, content = 200, json.dumps(search()).encode()
            case ["api", "repos", owner, name, "git", "trees", _] if (ROOT / owner / name).is_dir():
                status, content = 200, json.dumps(tree(ROOT / owner / name)).encode()
            case ["raw", owner, name, "c0ffee", *path] if (ROOT / owner / name).joinpath(*path).is_file():
                time.sleep(DELAY)
                status, content = 200, (ROOT / owner / name).joinpath(*path).read_bytes()
        self.send_response(status)
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)

    def log_message(self, *_):
        print(self.path, flush=True)


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), GitHub).serve_forever()
