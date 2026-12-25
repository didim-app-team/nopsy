"""vllm-rbln 최소 업스트림(:8000) + K8s Secret/ConfigMap 볼륨 동기화 모사(:6443)."""
import base64
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

KEYS_MOUNT_PATH = "/etc/nopsy/keys/keys.yaml"
SEED_KEYS_PATH = "/seed/keys.yaml"
SEED_MODELS_PATH = "/seed/models.yaml"

with open(SEED_KEYS_PATH, "r", encoding="utf-8") as f:
    INITIAL_KEYS = f.read()
with open(SEED_MODELS_PATH, "r", encoding="utf-8") as f:
    INITIAL_MODELS = f.read()

os.makedirs(os.path.dirname(KEYS_MOUNT_PATH), exist_ok=True)
with open(KEYS_MOUNT_PATH, "w", encoding="utf-8") as f:
    f.write(INITIAL_KEYS)

STATE = {
    "rv": 1,
    "keys_yaml": INITIAL_KEYS,
}


def write_keys_volume(text: str):
    tmp = KEYS_MOUNT_PATH + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        f.write(text)
    os.replace(tmp, KEYS_MOUNT_PATH)


def secret_doc():
    return {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": {
            "name": "nopsy-gateway-keys",
            "namespace": "nopsy-serving",
            "resourceVersion": str(STATE["rv"]),
        },
        "type": "Opaque",
        "data": {
            "keys.yaml": base64.b64encode(STATE["keys_yaml"].encode("utf-8")).decode("ascii")
        },
    }


class UpstreamHandler(BaseHTTPRequestHandler):
    def _send(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        self._send(200, {"status": "ok"})

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        self._send(
            200,
            {
                "id": "mock-1",
                "object": "chat.completion",
                "model": req.get("model"),
                "choices": [
                    {
                        "index": 0,
                        "finish_reason": "stop",
                        "message": {"role": "assistant", "content": "pong"},
                    }
                ],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4},
            },
        )

    def log_message(self, *a):
        pass


class KubeMockHandler(BaseHTTPRequestHandler):
    def _send(self, code, obj):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        p = self.path.split("?")[0]
        if p == "/api/v1/namespaces/nopsy-serving/secrets/nopsy-gateway-keys":
            self._send(200, secret_doc())
        elif p == "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-model-catalog":
            self._send(
                200,
                {
                    "apiVersion": "v1",
                    "kind": "ConfigMap",
                    "metadata": {
                        "name": "nopsy-model-catalog",
                        "namespace": "nopsy-serving",
                        "resourceVersion": "1",
                    },
                    "data": {"models.yaml": INITIAL_MODELS},
                },
            )
        elif p == "/api/v1/namespaces/nopsy-serving/configmaps/nopsy-routing":
            self._send(
                200,
                {
                    "apiVersion": "v1",
                    "kind": "ConfigMap",
                    "metadata": {
                        "name": "nopsy-routing",
                        "namespace": "nopsy-serving",
                        "resourceVersion": "1",
                    },
                    "data": {"virtual_models.yaml": "virtual_models: []\n"},
                },
            )
        elif p == "/apis/nopsy.ai/v1alpha1/namespaces/nopsy-serving/nopsymodels":
            self._send(
                200,
                {"apiVersion": "nopsy.ai/v1alpha1", "kind": "NopsyModelList", "items": []},
            )
        else:
            self._send(404, {"kind": "Status", "status": "Failure", "code": 404})

    def do_PUT(self):
        p = self.path.split("?")[0]
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        if p == "/api/v1/namespaces/nopsy-serving/secrets/nopsy-gateway-keys":
            if "stringData" in body and "keys.yaml" in body["stringData"]:
                STATE["keys_yaml"] = body["stringData"]["keys.yaml"]
            elif "data" in body and "keys.yaml" in body["data"]:
                STATE["keys_yaml"] = base64.b64decode(body["data"]["keys.yaml"]).decode("utf-8")
            STATE["rv"] += 1
            write_keys_volume(STATE["keys_yaml"])
            self._send(200, secret_doc())
        else:
            self._send(404, {"kind": "Status", "status": "Failure", "code": 404})

    def log_message(self, *a):
        pass


threading.Thread(target=HTTPServer(("0.0.0.0", 6443), KubeMockHandler).serve_forever, daemon=True).start()
HTTPServer(("0.0.0.0", 8000), UpstreamHandler).serve_forever()
