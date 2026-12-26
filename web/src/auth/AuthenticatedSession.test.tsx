import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { Suspense, lazy } from "react";
import { render, screen, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { HttpResponse, delay } from "msw";
import { graphql } from "msw/graphql";
import { getGraphQLEndpoint } from "../lib/api";
import { setSessionToken, getSessionToken } from "../lib/sessionToken";
import AuthenticatedSession from "./AuthenticatedSession";

const relayEndpoint = graphql.link(getGraphQLEndpoint());

const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  server.resetHandlers();
  localStorage.clear();
});
afterAll(() => server.close());

describe("AuthenticatedSession", () => {
  it("renders the login page when there is no token", async () => {
    render(
      <AuthenticatedSession>
        <div>authenticated content</div>
      </AuthenticatedSession>,
    );

    expect(
      await screen.findByRole("heading", { name: "Log in" }),
    ).toBeInTheDocument();
    expect(screen.queryByText("authenticated content")).not.toBeInTheDocument();
  });

  it("renders the authenticated tree when a token is present and the session query succeeds", async () => {
    setSessionToken("mtu_testid.test-token");
    server.use(
      relayEndpoint.query("CurrentUserProviderQuery", () =>
        HttpResponse.json({
          data: {
            me: {
              id: "user-1",
              email: "owner@example.com",
              name: "Olive Owner",
              enabled: true,
              isSuperuser: false,
              memberships: [],
            },
          },
        }),
      ),
    );

    render(
      <AuthenticatedSession>
        <div>authenticated content</div>
      </AuthenticatedSession>,
    );

    expect(
      await screen.findByText("authenticated content"),
    ).toBeInTheDocument();
  });

  it("clears the token and flips to the login page on a definitive 401", async () => {
    setSessionToken("mtu_testid.expired-token");
    server.use(
      relayEndpoint.query("CurrentUserProviderQuery", () =>
        HttpResponse.json({}, { status: 401 }),
      ),
    );

    render(
      <AuthenticatedSession>
        <div>authenticated content</div>
      </AuthenticatedSession>,
    );

    expect(
      await screen.findByRole("heading", { name: "Log in" }),
    ).toBeInTheDocument();
    await waitFor(() => expect(getSessionToken()).toBeNull());
    expect(
      screen.getByText("Your session has expired. Please log in again."),
    ).toBeInTheDocument();
  });

  // As in the app: `/app` is a chunk of its own, and React holds back what
  // follows its loading indicator for a moment.
  function renderFromAChunk() {
    const Chunk = lazy(async () => {
      await delay(20);
      return {
        default: () => (
          <AuthenticatedSession>
            <div>authenticated content</div>
          </AuthenticatedSession>
        ),
      };
    });
    render(
      <Suspense fallback={<p>chunk loading</p>}>
        <Chunk />
      </Suspense>,
    );
  }

  it("asks who the user is once, however fast the answer", async () => {
    setSessionToken("mtu_testid.test-token");
    let asked = 0;
    server.use(
      relayEndpoint.query("CurrentUserProviderQuery", () => {
        asked++;
        return HttpResponse.json({
          data: {
            me: {
              id: "user-1",
              email: "owner@example.com",
              name: "Olive Owner",
              enabled: true,
              isSuperuser: false,
              memberships: [],
            },
          },
        });
      }),
    );
    renderFromAChunk();
    expect(
      await screen.findByText("authenticated content"),
    ).toBeInTheDocument();
    expect(asked).toBe(1);
  });

  it("goes to the login page when that answer is a 401", async () => {
    setSessionToken("mtu_testid.expired-token");
    server.use(
      relayEndpoint.query("CurrentUserProviderQuery", () =>
        HttpResponse.json({}, { status: 401 }),
      ),
    );
    renderFromAChunk();
    expect(
      await screen.findByText("Your session has expired. Please log in again."),
    ).toBeInTheDocument();
    expect(getSessionToken()).toBeNull();
  });
});
