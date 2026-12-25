import { Suspense, useState } from "react";
import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  describe,
  expect,
  it,
} from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import UserEvent from "@testing-library/user-event";
import { setupServer } from "msw/node";
import { HttpResponse } from "msw";
import { graphql as mswGraphql } from "msw/graphql";
import {
  graphql,
  RelayEnvironmentProvider,
  useLazyLoadQuery,
} from "react-relay";
import { getGraphQLEndpoint } from "../lib/api";
import { createUnauthenticatedGraphQLEnvironment } from "../lib/environments";
import type { useFilteredPaginationTest_query$key } from "./__generated__/useFilteredPaginationTest_query.graphql";
import type { useFilteredPaginationTestQuery } from "./__generated__/useFilteredPaginationTestQuery.graphql";
import type {
  BillableItemFilterType,
  useFilteredPaginationTestRefetchQuery,
} from "./__generated__/useFilteredPaginationTestRefetchQuery.graphql";
import { useFilteredPagination } from "./useFilteredPagination";
import { useRefresh } from "./useRefresh";

const pageQuery = graphql`
  query useFilteredPaginationTestQuery(
    $instanceId: ID!
    $filter: BillableItemFilterType!
  ) @throwOnFieldError {
    ...useFilteredPaginationTest_query
      @arguments(instanceId: $instanceId, filter: $filter)
  }
`;

const listFragment = graphql`
  fragment useFilteredPaginationTest_query on QueryRoot
  @refetchable(queryName: "useFilteredPaginationTestRefetchQuery")
  @argumentDefinitions(
    instanceId: { type: "ID!" }
    filter: { type: "BillableItemFilterType!" }
    count: { type: "Int", defaultValue: 1 }
    cursor: { type: "String" }
  ) {
    billableItems(
      instanceId: $instanceId
      filter: $filter
      first: $count
      after: $cursor
    ) @connection(key: "useFilteredPaginationTest_billableItems") {
      edges {
        node {
          id
          description
        }
      }
    }
  }
`;

const server = setupServer();

/** The variables of every request after the page's own, in order. */
let asked: Array<Record<string, unknown>>;
let pageCalls: number;
/** Holds the list's answers back while set. */
let gate: Promise<void> | undefined;

/** Each answer has one row, named for what was asked for and when. */
function answer({ filter, cursor }: Record<string, unknown>) {
  const name = `${String(filter)} ${cursor ? "page 2" : "page 1"} #${asked.length}`;
  return {
    data: {
      billableItems: {
        edges: [
          {
            cursor: "c1",
            node: { __typename: "BillableItem", id: name, description: name },
          },
        ],
        pageInfo: { hasNextPage: true, endCursor: "c1" },
      },
    },
  };
}

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
beforeEach(() => {
  asked = [];
  pageCalls = 0;
  gate = undefined;
  const api = mswGraphql.link(getGraphQLEndpoint());
  server.use(
    api.query("useFilteredPaginationTestQuery", ({ variables }) => {
      pageCalls += 1;
      return HttpResponse.json(answer(variables));
    }),
    api.query(
      "useFilteredPaginationTestRefetchQuery",
      async ({ variables }) => {
        asked.push(variables);
        const response = answer(variables);
        await gate;
        return HttpResponse.json(response);
      },
    ),
  );
});
afterEach(() => server.resetHandlers());
afterAll(() => server.close());

function List({
  query,
  filter,
  fetchKey,
}: {
  query: useFilteredPaginationTest_query$key;
  filter: BillableItemFilterType;
  fetchKey: number;
}) {
  const { data, loadNext, isRefetching, refresh } = useFilteredPagination<
    useFilteredPaginationTestRefetchQuery,
    useFilteredPaginationTest_query$key
  >(listFragment, query, { filter }, fetchKey);
  return (
    <>
      <ul aria-busy={isRefetching}>
        {data.billableItems.edges.map(({ node }) => (
          <li key={node.id}>{node.description}</li>
        ))}
      </ul>
      <button onClick={() => loadNext(1)}>More</button>
      <button onClick={refresh}>Refresh from the list</button>
    </>
  );
}

function Page() {
  const [filter, setFilter] = useState<BillableItemFilterType>("ALL");
  const [initialFilter] = useState(filter);
  const [fetchKey, refresh] = useRefresh();
  const [, rerender] = useState(0);
  const query = useLazyLoadQuery<useFilteredPaginationTestQuery>(pageQuery, {
    instanceId: "inst-1",
    filter: initialFilter,
  });
  return (
    <>
      <button onClick={() => setFilter("UNBILLED")}>Unbilled</button>
      <button onClick={refresh}>Refresh from the page</button>
      <button onClick={() => rerender((n) => n + 1)}>Re-render</button>
      <List query={query} filter={filter} fetchKey={fetchKey} />
    </>
  );
}

const rows = () => screen.getAllByRole("listitem").map((li) => li.textContent);
const press = (name: string) =>
  UserEvent.click(screen.getByRole("button", { name }));
/** Long enough for a request still to come to have been made. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

async function open() {
  render(
    <RelayEnvironmentProvider
      environment={createUnauthenticatedGraphQLEnvironment()}
    >
      <Suspense fallback="loading">
        <Page />
      </Suspense>
    </RelayEnvironmentProvider>,
  );
  await screen.findByText("ALL page 1 #0");
}

const firstPage = (filter: string) =>
  expect.objectContaining({ instanceId: "inst-1", filter, cursor: null });

describe("useFilteredPagination", () => {
  it("asks for nothing on mount, or on a render that changes nothing", async () => {
    await open();
    await press("Re-render");
    await settle();
    expect(asked).toEqual([]);
    expect(pageCalls).toBe(1);
  });

  it("asks once for a new filter, keeping the rows on screen meanwhile", async () => {
    let release = () => {};
    gate = new Promise((resolve) => (release = resolve));
    await open();
    await press("Unbilled");
    await waitFor(() =>
      expect(screen.getByRole("list")).toHaveAttribute("aria-busy", "true"),
    );
    expect(rows()).toEqual(["ALL page 1 #0"]);
    expect(screen.queryByText("loading")).not.toBeInTheDocument();

    release();
    expect(await screen.findByText("UNBILLED page 1 #1")).toBeInTheDocument();
    await settle();
    expect(rows()).toEqual(["UNBILLED page 1 #1"]);
    expect(screen.getByRole("list")).toHaveAttribute("aria-busy", "false");
    expect(asked).toEqual([firstPage("UNBILLED")]);
    expect(pageCalls).toBe(1);
  });

  it.each(["Refresh from the page", "Refresh from the list"])(
    "%s: asks once each time, with the current filter, for the first page",
    async (button) => {
      await open();
      await press("Unbilled");
      await screen.findByText("UNBILLED page 1 #1");
      await press("More");
      await screen.findByText("UNBILLED page 2 #2");
      expect(rows()).toHaveLength(2);

      await press(button);
      await screen.findByText("UNBILLED page 1 #3");
      expect(rows()).toEqual(["UNBILLED page 1 #3"]);
      await press(button);
      await screen.findByText("UNBILLED page 1 #4");
      await settle();
      expect(asked.slice(2)).toEqual([
        firstPage("UNBILLED"),
        firstPage("UNBILLED"),
      ]);
      expect(pageCalls).toBe(1);
    },
  );
});
