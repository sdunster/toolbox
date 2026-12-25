import {
  createOperationDescriptor,
  type ConcreteRequest,
  type Environment,
  type FetchPolicy,
  type OperationType,
  type Variables,
  type VariablesOf,
} from "relay-runtime";
import { preloadedResponsesOf } from "./preloadedResponses";

/**
 * How a page asks its query: shared by the page and by whatever preloads it,
 * so the two can't come to ask different things.
 */
export interface PageQuery<TQuery extends OperationType, TInput> {
  /** The query's generated artifact. The `graphql` tag stays in the page. */
  request: ConcreteRequest;
  fetchPolicy: FetchPolicy;
  variables: (input: TInput) => VariablesOf<TQuery>;
}

/** One query with its variables filled in, ready to send. */
export interface QueryToPreload {
  request: ConcreteRequest;
  fetchPolicy: FetchPolicy;
  variables: Variables;
}

export function toPreload<TQuery extends OperationType, TInput>(
  query: PageQuery<TQuery, TInput>,
  input: TInput,
): QueryToPreload {
  return {
    request: query.request,
    fetchPolicy: query.fetchPolicy,
    variables: query.variables(input),
  };
}

/**
 * Sends the queries a page is about to make, for the page to pick up when it
 * renders. One its fetch policy would answer from the store isn't sent, since
 * the page wouldn't ask either. `guess` is for a page that may not be opened.
 */
export function preloadQueries(
  environment: Environment,
  queries: readonly QueryToPreload[],
  { guess }: { guess: boolean },
) {
  const responses = preloadedResponsesOf(environment);
  if (!responses) return;
  for (const { request, fetchPolicy, variables } of queries) {
    // Relay's own operation, because it fills in the variables' defaults: the
    // page's request will be made with these.
    const operation = createOperationDescriptor(request, variables);
    if (
      fetchPolicy === "store-or-network" &&
      environment.check(operation).status === "available"
    ) {
      continue;
    }
    responses.start(request.params, operation.request.variables, guess);
  }
}
