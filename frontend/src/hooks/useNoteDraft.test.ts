// src/hooks/useNoteDraft.test.ts
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { challengeKeys } from "@/api/challenges";
import { useNoteDraft, type SaveOutcome } from "@/hooks/useNoteDraft";
import { runSessionEnd } from "@/lib/session-end";
import { noteResponse } from "@/test/api-fixtures";
import { deferred, fakeApi, type FakeReply } from "@/test/fake-api";
import { testQueryClient, withClient } from "@/test/query";

const note = noteResponse({ title: "Leak", body: "base", revision: 1 });
const theirs = noteResponse({ title: "Theirs", body: "their text", revision: 2 });
const ONE = `/workspaces/ws/challenges/heap-101/notes/${note.id}`;
const [PATCH, GET] = [`PATCH ${ONE}`, `GET ${ONE}`];
const NOTE = challengeKeys.note("ws", "heap-101", note.id);
const NOTES = challengeKeys.notes("ws", "heap-101");
const ok = (data: unknown) => ({ status: 200, data });
const stale = { status: 409, data: { error: "stale_revision" } };
const missing = { status: 404, data: { error: "note_not_found" } };

/** `saves` answers each save in turn. */
function setup(saves: (FakeReply | Promise<FakeReply>)[] = [], read: FakeReply = ok(theirs)) {
  const queue = [...saves];
  const server = fakeApi({ [PATCH]: () => queue.shift()!, [GET]: read });
  const client = testQueryClient();
  client.setQueryData(NOTE, note);
  client.setQueryData(NOTES, {});
  const { result, rerender } = renderHook(({ shown }) => useNoteDraft("ws", "heap-101", shown), {
    initialProps: { shown: note },
    wrapper: withClient(client),
  });
  const run = async (action: "save" | "keepMine") => {
    let outcome!: SaveOutcome;
    await act(async () => {
      outcome = await result.current[action]();
    });
    return outcome;
  };
  const sent = () => server.requests.filter(({ method }) => method === "PATCH").map(({ body }) => body);
  return { server, client, result, rerender, run, sent };
}

describe("a draft", () => {
  it("sends only what changed, from the revision it started at, then starts again from the answer", async () => {
    const saved = noteResponse({ title: "Leak", body: "mine", revision: 2 });
    const { result, client, run, sent } = setup([ok(saved)]);
    expect(result.current.dirty).toBe(false);
    act(() => result.current.change({ body: "mine" }));
    expect(result.current.dirty).toBe(true);
    expect(await run("save")).toEqual({ status: "saved", note: saved });
    expect(sent()).toEqual([{ body: "mine", revision: 1 }]);
    expect(result.current).toMatchObject({ dirty: false, isSaving: false, outdated: false });
    expect(client.getQueryData(NOTE)).toEqual(saved);
    expect(client.getQueryState(NOTES)?.isInvalidated).toBe(true);
  });

  it("sends nothing when nothing changed, or changed back", async () => {
    const { result, run, server } = setup();
    act(() => result.current.change({ kind: "idea", title: "x" }));
    act(() => result.current.change({ kind: note.kind, title: note.title }));
    expect(await run("save")).toEqual({ status: "unchanged" });
    expect(server.requests).toEqual([]);
  });

  it("saves a change made in the same event", async () => {
    const { result, sent } = setup([ok(noteResponse({ body: "mine", revision: 2 }))]);
    await act(async () => {
      result.current.change({ title: "New" });
      result.current.change({ body: "mine" });
      await result.current.save();
    });
    expect(sent()).toEqual([{ title: "New", body: "mine", revision: 1 }]);
  });

  it("keeps what is typed while it is being saved, and takes the rest as the API wrote it", async () => {
    const answer = deferred<FakeReply>();
    const { result } = setup([answer.promise]);
    act(() => result.current.change({ title: " New ", body: "mine" }));
    let saving!: Promise<SaveOutcome>;
    act(() => {
      saving = result.current.save();
    });
    expect(result.current.isSaving).toBe(true);
    act(() => result.current.change({ body: "mine and more" }));
    answer.resolve(ok(noteResponse({ title: "New", body: "mine", revision: 2 })));
    await act(() => saving);
    expect(result.current.fields).toMatchObject({ title: "New", body: "mine and more" });
    expect(result.current.dirty).toBe(true);
  });

  it("sends one save at a time: two from one revision would be in conflict", async () => {
    const answer = deferred<FakeReply>();
    const { result, sent } = setup([answer.promise, ok(noteResponse({ body: "b", revision: 3 }))]);
    act(() => result.current.change({ body: "a" }));
    let both!: Promise<SaveOutcome[]>;
    act(() => {
      both = Promise.all([result.current.save(), result.current.save()]);
    });
    answer.resolve(ok(noteResponse({ title: "Leak", body: "a", revision: 2 })));
    await act(async () => expect((await both).map(({ status }) => status)).toEqual(["saved", "saved"]));
    expect(sent()).toHaveLength(1);
    // The next one leaves, from the revision just written.
    act(() => result.current.change({ body: "b" }));
    await act(() => result.current.save());
    expect(sent()[1]).toEqual({ body: "b", revision: 2 });
  });

  it("is not touched by the note read again, which it says is later", () => {
    const { result, rerender } = setup();
    act(() => result.current.change({ body: "mine" }));
    rerender({ shown: theirs });
    expect(result.current).toMatchObject({ outdated: true, dirty: true, fields: { title: "Leak", body: "mine" } });
    act(() => result.current.reset());
    expect(result.current).toMatchObject({ outdated: false, dirty: false, fields: { title: "Theirs", body: "their text" } });
  });

  it("is reset to what was saved, even if the page still has the note before", async () => {
    const { result, run } = setup([ok(noteResponse({ body: "mine", revision: 2 }))]);
    act(() => result.current.change({ body: "mine" }));
    await run("save");
    act(() => result.current.change({ body: "more" }));
    act(() => result.current.reset());
    expect(result.current.fields.body).toBe("mine");
  });

  it("stays whole when a save fails, and can be saved again", async () => {
    const { result, run } = setup([{ status: 503 }, ok(noteResponse({ body: "mine", revision: 2 }))]);
    act(() => result.current.change({ body: "mine" }));
    expect(await run("save")).toMatchObject({ status: "failed", error: { code: "service_unavailable" } });
    expect(result.current).toMatchObject({ dirty: true, isSaving: false, error: { code: "service_unavailable" } });
    expect(result.current.fields.body).toBe("mine");
    expect(await run("save")).toMatchObject({ status: "saved" });
    expect(result.current.error).toBeNull();
  });
});

describe("a conflict", () => {
  async function inConflict(...next: FakeReply[]) {
    const all = setup([stale, ...next]);
    act(() => all.result.current.change({ body: "mine" }));
    const outcome = await all.run("save");
    return { ...all, outcome };
  }

  it("keeps the draft and gives both sides", async () => {
    const { result, client, outcome } = await inConflict();
    expect(outcome).toEqual({ status: "conflict", conflict: { theirs, base: note } });
    expect(result.current).toMatchObject({
      conflict: { theirs, base: note },
      error: null,
      isSaving: false,
      dirty: true,
      fields: { title: "Leak", body: "mine" },
    });
    expect(client.getQueryData(NOTE)).toEqual(theirs);
  });

  it("keepMine writes what was changed here, and leaves their other fields", async () => {
    const merged = noteResponse({ title: "Theirs", body: "mine", revision: 3 });
    const { result, run, sent } = await inConflict(ok(merged));
    expect(await run("keepMine")).toEqual({ status: "saved", note: merged });
    expect(sent()[1]).toEqual({ body: "mine", revision: 2 });
    expect(result.current).toMatchObject({ conflict: null, dirty: false, fields: { title: "Theirs", body: "mine" } });
  });

  it("comes back if the note changes once more, or if save is called instead", async () => {
    const { result, run, sent } = await inConflict(stale, stale);
    expect((await run("keepMine")).status).toBe("conflict");
    expect((await run("save")).status).toBe("conflict");
    expect(sent().map((body) => (body as { revision: number }).revision)).toEqual([1, 2, 1]);
    expect(result.current.fields.body).toBe("mine");
  });

  it("is still there when keepMine fails", async () => {
    const { result, run } = await inConflict({ status: 503 });
    expect((await run("keepMine")).status).toBe("failed");
    expect(result.current.conflict?.theirs).toEqual(theirs);
  });

  it("takeTheirs drops the draft", async () => {
    const { result } = await inConflict();
    act(() => result.current.takeTheirs());
    expect(result.current).toMatchObject({ conflict: null, dirty: false, fields: { title: "Theirs", body: "their text" } });
  });

  it("keepMine with nothing left of mine takes theirs, and sends nothing", async () => {
    const { result, run, sent } = await inConflict();
    act(() => result.current.change({ body: "base" }));
    expect(await run("keepMine")).toEqual({ status: "unchanged" });
    expect(sent()).toHaveLength(1);
    expect(result.current).toMatchObject({ conflict: null, fields: { body: "their text" } });
  });
});

describe("a note deleted meanwhile", () => {
  it.each([
    ["when saving", [missing], undefined],
    ["when reading the other side", [stale], missing],
  ])("leaves the draft, and the note in the cache: %s", async (_when, saves, read) => {
    const { result, client, run } = setup(saves, read);
    act(() => result.current.change({ body: "mine" }));
    expect(await run("save")).toEqual({ status: "gone" });
    expect(result.current).toMatchObject({ gone: true, error: null, isSaving: false, fields: { body: "mine" } });
    expect(client.getQueryData(NOTE)).toEqual(note);
    expect(client.getQueryState(NOTES)?.isInvalidated).toBe(true);
  });
});

it("fills no cache once the session is over", async () => {
  const answers = [deferred<FakeReply>(), deferred<FakeReply>()];
  for (const [answer, reply] of [
    [answers[0], ok(noteResponse({ body: "mine", revision: 2 }))],
    [answers[1], stale],
  ] as const) {
    const { result, client } = setup([answer.promise]);
    act(() => result.current.change({ body: "mine" }));
    let saving!: Promise<SaveOutcome>;
    act(() => {
      saving = result.current.save();
    });
    client.clear();
    runSessionEnd();
    answer.resolve(reply);
    await act(() => saving);
    expect(client.getQueryCache().getAll()).toEqual([]);
  }
});
