"""Official Python SDK acceptance for the 15 history and memory store operations.

Run only against an isolated Mini with disposable databases, a local model
and openai==3.76.1. Set PERI_SWARM_BASE_URL (including /v1), PERI_SWARM_API_KEY
and PERI_SWARM_MODEL. Memory stores remain until the test database is dropped.
"""
import os
from contextlib import contextmanager
from itertools import islice
from urllib.parse import urlsplit
from uuid import uuid4

import openai
from openai.types.beta.agent_session import AgentSession


@contextmanager
def rejects(exception):
    try:
        yield
    except exception:
        return
    raise AssertionError(f"expected {exception.__name__}")


def check_store_listing(page, created):
    """Use SDK token pagination. Never walk an unbounded listing."""
    assert len(page.data) == 1 and page.has_next_page() and page.next
    ids = [store.id for store in islice(page, 10)]
    assert len(ids) == len(set(ids)), "repeated store"
    assert set(created) <= set(ids), "missing store"


def exercise(client):
    api = client.beta.agents
    history = api.history_stores
    memory = api.memory_stores
    notes = memory.notes
    run_id = uuid4().hex
    metadata = {"test_run": run_id}
    histories = set()
    sessions = set()
    note_revisions = {}
    try:
        h = history.create(name="历史", metadata=metadata)
        histories.add(h.id)
        empty = history.create()
        histories.add(empty.id)
        assert empty.name is None and empty.metadata is None
        assert h.id.startswith("histstore_") and h.created_at > 0
        assert history.retrieve(h.id).metadata == metadata
        assert history.update(h.id, name="已更新").metadata == metadata
        assert history.retrieve(h.id).name == "已更新"
        check_store_listing(history.list(limit=1), histories)
        assert history.sessions.list(empty.id).data == []
        for _ in range(2):
            session = api.sessions.create(
                agent={"model": os.environ["PERI_SWARM_MODEL"]},
                environment={"type": "none"},
                metadata=metadata,
            )
            sessions.add(session.id)
            # Peri extension seeds membership. Read it only via the SDK.
            for _ in range(2):
                enrolled = client.post(
                    f"/agents/history_stores/{h.id}/sessions",
                    cast_to=AgentSession,
                    body={"session_id": session.id},
                )
                assert enrolled.id == session.id
        members = history.sessions.list(h.id, limit=1)
        assert members.has_next_page() and len(members.data) == 1
        assert sorted(x.id for x in islice(members, 3)) == sorted(sessions)
        removed = next(iter(sessions))
        api.sessions.delete(removed)
        sessions.remove(removed)
        assert [x.id for x in history.sessions.list(h.id, limit=1)] == list(sessions)
        assert history.sessions.list(empty.id).data == []
        deleted = history.delete(h.id)
        histories.remove(h.id)
        assert deleted.id == h.id and deleted.deleted is True
        with rejects(openai.NotFoundError):
            history.retrieve(h.id)
        assert api.sessions.retrieve(next(iter(sessions))).id in sessions
        print("history store + membership: 6/6 SDK operations passed", flush=True)

        m = memory.create(name="记忆", metadata=metadata)
        other = memory.create()
        assert m.id.startswith("memstore_") and m.created_at > 0
        assert memory.retrieve(m.id).metadata == metadata
        assert memory.update(m.id, name="renamed").metadata == metadata
        assert memory.retrieve(m.id).name == "renamed"
        check_store_listing(memory.list(limit=1), [m.id, other.id])
        with rejects(openai.NotFoundError):
            history.retrieve(m.id)
        with rejects(openai.NotFoundError):
            memory.retrieve(empty.id)
        print("memory store: 4/4 SDK operations passed", flush=True)

        for path in ("project/问候.md", "project/second.md"):
            item = notes.create(m.id, path=path, content="你好")
            note_revisions[(m.id, item.id)] = item.revision
            assert item.path == path and item.content == "你好"
            assert item.revision == 1 and item.id.startswith("note_")
            assert item.created_at == item.updated_at
        with rejects(openai.ConflictError):
            notes.create(m.id, path=item.path, content="duplicate")
        with rejects(openai.NotFoundError):
            notes.retrieve(item.id, store_id=other.id)
        page = notes.list(m.id, limit=1)
        assert page.has_next_page() and len(page.data) == 1
        listed = list(islice(page, 3))
        expected_ids = sorted((k[1] for k in note_revisions), reverse=True)
        assert [row.id for row in listed] == expected_ids
        assert all("content" not in row.model_dump() for row in listed)
        updated = notes.update(
            item.id, store_id=m.id, expected_revision=item.revision, content="新版本"
        )
        note_revisions[(m.id, item.id)] = updated.revision
        assert updated.revision == 2
        assert notes.retrieve(item.id, store_id=m.id).content == "新版本"
        with rejects(openai.ConflictError):
            notes.update(item.id, store_id=m.id, expected_revision=1, content="stale")
        with rejects(openai.ConflictError):
            notes.delete(item.id, store_id=m.id, expected_revision=1)
        deleted = notes.delete(item.id, store_id=m.id, expected_revision=2)
        del note_revisions[(m.id, item.id)]
        assert deleted.id == item.id and deleted.deleted is True
        with rejects(openai.NotFoundError):
            notes.retrieve(item.id, store_id=m.id)
        print("memory notes: 5/5 SDK operations passed", flush=True)
    finally:
        for (store_id, note_id), revision in note_revisions.items():
            notes.delete(note_id, store_id=store_id, expected_revision=revision)
        for session_id in sessions:
            api.sessions.delete(session_id)
        for store_id in histories:
            history.delete(store_id)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("This script requires Python assertions.")
    base = os.environ["PERI_SWARM_BASE_URL"]
    if urlsplit(base).hostname not in ("localhost", "127.0.0.1", "::1"):
        raise SystemExit("Only an isolated local gateway is supported.")
    with openai.OpenAI(
        api_key=os.environ["PERI_SWARM_API_KEY"],
        base_url=base,
        http_client=openai.DefaultHttpxClient(trust_env=False, follow_redirects=False),
        timeout=10,
        max_retries=0,
        _strict_response_validation=True,
    ) as client:
        exercise(client)
    print(f"OpenAI Python {openai.__version__} strict response validation: 15/15")
