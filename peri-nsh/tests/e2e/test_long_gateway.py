"""Exercise the synthetic Mini stream through its real HTTP routes."""
from http.client import HTTPConnection
import json
from pathlib import Path
import threading
import unittest

from long_gateway import API, Gateway, REPLY


class GatewayReplayTest(unittest.TestCase):
    def test_reconnect_and_retried_submission_leave_one_durable_copy(self):
        with Gateway(Path.cwd(), 20) as gateway:
            thread = threading.Thread(target=gateway.serve_forever, daemon=True)
            thread.start()
            try:
                route = f"{API}/{gateway.sid}/events"
                cursor = len(gateway.items)

                def request(method, query="", key="first", prompt="one"):
                    headers = {"Authorization": "Bearer " + gateway.key}
                    body = None
                    if method == "POST":
                        headers["Idempotency-Key"] = key
                        body = json.dumps({"events": [{"input": [{"content": [{"text": prompt}]}]}]})
                    connection = HTTPConnection(*gateway.server_address, timeout=5)
                    self.addCleanup(connection.close)
                    connection.request(method, route + query, body=body, headers=headers)
                    return connection.getresponse()

                original = request("GET")
                first = json.load(request("POST"))
                self.assertEqual(first["disposition"], "inserted")
                replay = request("GET", f"?afterSeq={cursor}")
                frames = original.read()
                self.assertEqual(replay.read(), frames)
                self.assertEqual(json.load(request("POST"))["disposition"], "existing")
                self.assertEqual(request("POST", prompt="conflict").status, 409)
                self.assertEqual(request("GET", f"?afterSeq={cursor}").read(), frames)
                self.assertEqual(gateway.prompts, ["one"])
                self.assertEqual(len(gateway.items), cursor + 2)
                self.assertEqual(len(gateway.turns), 11)
                for kind, rows in [("items", gateway.items), ("turns", gateway.turns)]:
                    self.assertEqual(len(gateway.positions[kind]), len(rows))
                second = json.load(request("POST", key="second", prompt="two"))
                self.assertNotEqual(first["inputId"], second["inputId"])
                stream = request("GET", f"?afterSeq={cursor + 2}").read()
                data = [json.loads(line[6:]) for line in stream.splitlines() if line.startswith(b"data: ")]
                self.assertEqual(data[-1]["turn_id"], "turn_input_" + second["inputId"])
                self.assertEqual("".join(e["delta"] for e in data[:-1]), REPLY)
                self.assertEqual(len(gateway.items), cursor + 4)
            finally:
                gateway.shutdown()
                thread.join()


if __name__ == "__main__":
    unittest.main()
