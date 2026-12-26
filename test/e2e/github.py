"""The parts of GitHub's API berth uses, with an App that is installed on me/app.

GET /revoked lists the tokens that were revoked.
"""

import datetime
import json
from http.server import BaseHTTPRequestHandler, HTTPServer

minted = 0
revoked = []


class GitHub(BaseHTTPRequestHandler):
    def answer(self, code, body):
        self.send_response(code)
        self.end_headers()
        if body is not None:
            self.wfile.write(json.dumps(body).encode())

    def do_GET(self):
        if self.path == "/revoked":
            self.answer(200, revoked)
        elif self.path == "/repos/me/app/installation":
            self.answer(200, {"id": 7})
        else:
            self.answer(404, {"message": "Not Found"})

    def do_POST(self):
        global minted
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/app/installations/7/access_tokens" or body["repositories"] != ["app"]:
            self.answer(422, {"message": "Unprocessable"})
            return
        minted += 1
        expires = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=1)
        self.answer(201, {"token": f"ghs_{minted}", "expires_at": expires.strftime("%Y-%m-%dT%H:%M:%SZ")})

    def do_DELETE(self):
        revoked.append(self.headers["Authorization"].removeprefix("Bearer "))
        self.answer(204, None)


HTTPServer(("", 8080), GitHub).serve_forever()
