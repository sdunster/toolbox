import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createOperationDescriptor,
  fetchQuery,
  type GraphQLTaggedNode,
} from "relay-runtime";
import ticketThreadPageRequest from "../app/tickets/__generated__/TicketThreadPageQuery.graphql";
import noteFormMutation from "../app/tickets/__generated__/NoteFormMutation.graphql";
import { createAuthenticatedGraphQLEnvironment } from "./environments";
import { preloadQueries, type QueryToPreload } from "./pageQuery";
import { GUESS_LASTS_MS, OPENING_LASTS_MS } from "./preloadedResponses";

const send = vi.fn<typeof fetch>();
const unauthorized = vi.fn();

function newEnvironment() {
  return createAuthenticatedGraphQLEnvironment(
    () => Promise.resolve("mtu_testid.test-token"),
    () => {},
    unauthorized,
  );
}

const ticket = (id: string): QueryToPreload => ({
  request: ticketThreadPageRequest,
  fetchPolicy: "store-or-network",
  variables: { id },
});

/** What a page does: ask Relay, which goes to the network function. */
const ask = (environment: ReturnType<typeof newEnvironment>, id: string) =>
  fetchQuery(environment, ticketThreadPageRequest as GraphQLTaggedNode, {
    id,
  }).toPromise();

beforeEach(() => {
  vi.stubGlobal("fetch", send);
  send.mockImplementation(async () =>
    Response.json({ data: { ticket: null } }),
  );
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  send.mockReset();
  unauthorized.mockReset();
});

describe("preloadQueries", () => {
  it("answers the page's request, once, whether or not it has arrived", async () => {
    const environment = newEnvironment();
    preloadQueries(environment, [ticket("t1")], { guess: false });
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(1);

    // Asking again is a refresh, and goes to the server.
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(2);
  });

  it("sends one request however often it is asked for", async () => {
    const environment = newEnvironment();
    preloadQueries(environment, [ticket("t1")], { guess: true });
    preloadQueries(environment, [ticket("t1")], { guess: true });
    preloadQueries(environment, [ticket("t1")], { guess: false });
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("is only for the same variables", async () => {
    const environment = newEnvironment();
    preloadQueries(environment, [ticket("t1")], { guess: false });
    await ask(environment, "t2");
    expect(send).toHaveBeenCalledTimes(2);
  });

  it("passes a failure on, and the next try asks again", async () => {
    const environment = newEnvironment();
    send.mockResolvedValueOnce(new Response("", { status: 500 }));
    preloadQueries(environment, [ticket("t1")], { guess: false });
    await expect(ask(environment, "t1")).rejects.toThrow("HTTP 500");
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(2);
  });

  it("ends the session on a 401, like any request", async () => {
    send.mockResolvedValueOnce(new Response("", { status: 401 }));
    preloadQueries(newEnvironment(), [ticket("t1")], { guess: true });
    await vi.waitFor(() => expect(unauthorized).toHaveBeenCalledTimes(1));
  });

  it("drops a guess that has gone stale, but keeps an opening page's", async () => {
    vi.useFakeTimers();
    const environment = newEnvironment();
    preloadQueries(environment, [ticket("t1")], { guess: true });
    preloadQueries(environment, [ticket("t2")], { guess: true });
    preloadQueries(environment, [ticket("t2")], { guess: false });
    await vi.advanceTimersByTimeAsync(GUESS_LASTS_MS);
    expect(send).toHaveBeenCalledTimes(2);
    await ask(environment, "t2");
    expect(send).toHaveBeenCalledTimes(2);
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(3);

    // Though not for ever: the page may never have opened.
    preloadQueries(environment, [ticket("t3")], { guess: false });
    await vi.advanceTimersByTimeAsync(OPENING_LASTS_MS);
    await ask(environment, "t3");
    expect(send).toHaveBeenCalledTimes(5);
  });

  it("drops what was fetched before a mutation", async () => {
    const environment = newEnvironment();
    preloadQueries(environment, [ticket("t1")], { guess: true });
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    await environment
      .executeMutation({
        operation: createOperationDescriptor(noteFormMutation, {}),
      })
      .toPromise()
      .catch(() => {});
    expect(send).toHaveBeenCalledTimes(2);
    await ask(environment, "t1");
    expect(send).toHaveBeenCalledTimes(3);
  });

  it("asks nothing the store can answer, unless the page would anyway", async () => {
    const environment = newEnvironment();
    await ask(environment, "t1");
    preloadQueries(environment, [ticket("t1")], { guess: false });
    await Promise.resolve();
    expect(send).toHaveBeenCalledTimes(1);
    preloadQueries(
      environment,
      [{ ...ticket("t1"), fetchPolicy: "store-and-network" }],
      { guess: false },
    );
    await vi.waitFor(() => expect(send).toHaveBeenCalledTimes(2));
  });
});
