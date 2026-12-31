"""A stand-in for GitHub: serves the folders owner/repository/... below a directory.

    python mock_github.py <directory> <port> [seconds to wait before sending a file]

Point the app at it with WALLPAPER_GITHUB_SERVER=http://127.0.0.1:<port>. With the key "good-key",
files can also be added to the repositories. me/walls was once called me/old-walls.
"""

import base64
import hashlib
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import unquote, urlsplit

ROOT = Path(sys.argv[1])
DELAY = float(sys.argv[3]) if len(sys.argv) > 3 else 0


# What has been sent: the contents of files by their ids, and what trees and commits consist of.
blobs, trees = {}, {}


def files(repository):
    return [file for file in sorted(repository.rglob("*")) if file.is_file()]


def git_id(content):
    return hashlib.sha1(b"blob %d\0" % len(content) + content).hexdigest()


def tree(repository):
    entries = []
    for file in files(repository):
        content = file.read_bytes()
        sha = git_id(content)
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


def save(repository, path, content):
    target = repository / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(content)


def change(repository, method, path, given):
    """Does what GitHub's Git database does. The branch is always main, its latest commit c0ffee."""
    if method == "PUT" and path[0] == "contents":
        save(repository, "/".join(path[1:]), base64.b64decode(given["content"]))
        return 201, {}
    if not files(repository):
        return 409, {"message": "Git Repository is empty."}
    match method, path:
        case "POST", ["git", "blobs"]:
            text = given["content"]
            content = base64.b64decode(text) if given.get("encoding") == "base64" else text.encode()
            blobs[git_id(content)] = content
            return 201, {"sha": git_id(content)}
        case "POST", ["git", "trees"]:
            trees[f"tree{len(trees)}"] = {entry["path"]: entry["sha"] for entry in given["tree"]}
            return 201, {"sha": f"tree{len(trees) - 1}"}
        case "POST", ["git", "commits"]:
            print("COMMIT", json.dumps(given["message"]), flush=True)
            trees[f"commit of {given['tree']}"] = trees[given["tree"]]
            return 201, {"sha": f"commit of {given['tree']}"}
        case "PATCH", ["git", "refs", "heads", "main"]:
            for name, sha in trees[given["sha"]].items():
                save(repository, name, blobs[sha])
            return 200, {}
    return 404, {"message": "Not Found"}


class GitHub(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def has_moved(self):
        """Sends whoever uses the old name of a repository on to where it is now."""
        if "/me/old-walls" not in self.path:
            return False
        self.send_response(301 if self.command == "GET" else 307)
        self.send_header("Location", f"http://{self.headers['Host']}{self.path.replace('/me/old-walls', '/me/walls')}")
        self.send_header("Content-Length", "0")
        self.end_headers()
        return True

    def do_GET(self):
        if self.has_moved():
            return
        status, content = 404, b'{"message": "Not Found"}'
        match unquote(urlsplit(self.path).path).strip("/").split("/"):
            case ["api", "repos", owner, name] if (ROOT / owner / name).is_dir():
                status, content = 200, b'{"default_branch": "main", "archived": false}'
            case ["api", "repos", owner, name, "git", *_] if (ROOT / owner / name).is_dir() and not files(ROOT / owner / name):
                status, content = 409, b'{"message": "Git Repository is empty."}'
            case ["api", "repos", _, _, "git", "ref", "heads", "main"]:
                status, content = 200, b'{"object": {"sha": "c0ffee"}}'
            case ["api", "repos", _, _, "git", "commits", "c0ffee"]:
                status, content = 200, b'{"tree": {"sha": "c0ffee"}}'
            case ["api", "search", "repositories"]:
                status, content = 200, json.dumps(search()).encode()
            case ["api", "repos", owner, name, "git", "trees", _] if (ROOT / owner / name).is_dir():
                status, content = 200, json.dumps(tree(ROOT / owner / name)).encode()
            case ["raw", owner, name, "c0ffee", *path] if (ROOT / owner / name).joinpath(*path).is_file():
                time.sleep(DELAY)
                status, content = 200, (ROOT / owner / name).joinpath(*path).read_bytes()
        self.answer(status, content)

    def do_POST(self):
        given = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.has_moved():
            return
        path = unquote(urlsplit(self.path).path).strip("/").split("/")
        status, answer = 404, {"message": "Not Found"}
        if path[:2] == ["api", "repos"] and (ROOT / path[2] / path[3]).is_dir():
            key = self.headers.get("Authorization", "")
            if key == "Bearer good-key":
                status, answer = change(ROOT / path[2] / path[3], self.command, path[4:], given)
            elif key == "Bearer expired":
                status, answer = 401, {"message": "Bad credentials"}
            else:
                status, answer = 403, {"message": "Resource not accessible by personal access token"}
        self.answer(status, json.dumps(answer).encode())

    do_PUT = do_PATCH = do_POST

    def answer(self, status, content):
        self.send_response(status)
        self.send_header("Content-Length", str(len(content)))
        self.end_headers()
        self.wfile.write(content)

    def log_message(self, *_):
        print(self.path, flush=True)


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[2])), GitHub).serve_forever()
