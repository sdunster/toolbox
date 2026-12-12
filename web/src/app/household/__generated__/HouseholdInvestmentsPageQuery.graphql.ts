/**
 * @generated SignedSource<<b0d67a8f574dd593aa68ea8a30d87e12>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdInvestmentsPageQuery$variables = {
  instanceId: string;
};
export type HouseholdInvestmentsPageQuery$data = {
  readonly householdAccounts: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdPeople: ReadonlyArray<{
    readonly archived: boolean;
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdPortfolio: {
    readonly groups: ReadonlyArray<{
      readonly figures: {
        readonly costBaseCents: number;
        readonly investedCents: number;
        readonly marketValueCents: number | null | undefined;
        readonly totalReturnBps: number | null | undefined;
        readonly totalReturnCents: number | null | undefined;
        readonly unrealisedCents: number | null | undefined;
      };
      readonly ownerPersonIds: ReadonlyArray<string>;
    }>;
    readonly holdings: ReadonlyArray<{
      readonly currency: string;
      readonly figures: {
        readonly costBaseCents: number;
        readonly investedCents: number;
        readonly marketValueCents: number | null | undefined;
        readonly totalReturnBps: number | null | undefined;
        readonly totalReturnCents: number | null | undefined;
        readonly unrealisedCents: number | null | undefined;
      };
      readonly id: string;
      readonly name: string;
      readonly ownerPersonIds: ReadonlyArray<string>;
      readonly priceDate: string | null | undefined;
      readonly problems: ReadonlyArray<string>;
      readonly symbol: string;
      readonly unitPrice: string | null | undefined;
      readonly units: string;
    }>;
    readonly problems: ReadonlyArray<string>;
    readonly totals: {
      readonly costBaseCents: number;
      readonly incomeCents: number;
      readonly investedCents: number;
      readonly marketValueCents: number | null | undefined;
      readonly realisedCents: number;
      readonly totalReturnBps: number | null | undefined;
      readonly totalReturnCents: number | null | undefined;
      readonly unrealisedCents: number | null | undefined;
      readonly unrealisedTaxableCents: number | null | undefined;
    };
  };
};
export type HouseholdInvestmentsPageQuery = {
  response: HouseholdInvestmentsPageQuery$data;
  variables: HouseholdInvestmentsPageQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = [
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "instanceId"
  }
],
v1 = {
  "kind": "Variable",
  "name": "instanceId",
  "variableName": "instanceId"
},
v2 = [
  (v1/*: any*/)
],
v3 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "problems",
  "storageKey": null
},
v4 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "costBaseCents",
  "storageKey": null
},
v5 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "investedCents",
  "storageKey": null
},
v6 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "marketValueCents",
  "storageKey": null
},
v7 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "unrealisedCents",
  "storageKey": null
},
v8 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "totalReturnCents",
  "storageKey": null
},
v9 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "totalReturnBps",
  "storageKey": null
},
v10 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "ownerPersonIds",
  "storageKey": null
},
v11 = {
  "alias": null,
  "args": null,
  "concreteType": "HouseholdReturnFigures",
  "kind": "LinkedField",
  "name": "figures",
  "plural": false,
  "selections": [
    (v4/*: any*/),
    (v5/*: any*/),
    (v6/*: any*/),
    (v7/*: any*/),
    (v8/*: any*/),
    (v9/*: any*/)
  ],
  "storageKey": null
},
v12 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "id",
  "storageKey": null
},
v13 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "name",
  "storageKey": null
},
v14 = [
  {
    "alias": null,
    "args": (v2/*: any*/),
    "concreteType": "HouseholdPortfolio",
    "kind": "LinkedField",
    "name": "householdPortfolio",
    "plural": false,
    "selections": [
      (v3/*: any*/),
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdReturnFigures",
        "kind": "LinkedField",
        "name": "totals",
        "plural": false,
        "selections": [
          (v4/*: any*/),
          (v5/*: any*/),
          (v6/*: any*/),
          (v7/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "unrealisedTaxableCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "realisedCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "incomeCents",
            "storageKey": null
          },
          (v8/*: any*/),
          (v9/*: any*/)
        ],
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdPortfolioGroup",
        "kind": "LinkedField",
        "name": "groups",
        "plural": true,
        "selections": [
          (v10/*: any*/),
          (v11/*: any*/)
        ],
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdHoldingInfo",
        "kind": "LinkedField",
        "name": "holdings",
        "plural": true,
        "selections": [
          (v12/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "symbol",
            "storageKey": null
          },
          (v13/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "currency",
            "storageKey": null
          },
          (v10/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "units",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "unitPrice",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "priceDate",
            "storageKey": null
          },
          (v3/*: any*/),
          (v11/*: any*/)
        ],
        "storageKey": null
      }
    ],
    "storageKey": null
  },
  {
    "alias": null,
    "args": [
      {
        "kind": "Literal",
        "name": "includeArchived",
        "value": true
      },
      (v1/*: any*/)
    ],
    "concreteType": "HouseholdPerson",
    "kind": "LinkedField",
    "name": "householdPeople",
    "plural": true,
    "selections": [
      (v12/*: any*/),
      (v13/*: any*/),
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "archived",
        "storageKey": null
      }
    ],
    "storageKey": null
  },
  {
    "alias": null,
    "args": (v2/*: any*/),
    "concreteType": "HouseholdAccount",
    "kind": "LinkedField",
    "name": "householdAccounts",
    "plural": true,
    "selections": [
      (v12/*: any*/),
      (v13/*: any*/)
    ],
    "storageKey": null
  }
];
return {
  "fragment": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Fragment",
    "metadata": {
      "throwOnFieldError": true
    },
    "name": "HouseholdInvestmentsPageQuery",
    "selections": (v14/*: any*/),
    "type": "QueryRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdInvestmentsPageQuery",
    "selections": (v14/*: any*/)
  },
  "params": {
    "cacheID": "2ed7c5cf7cdd308d3589bb8b1d54a0ce",
    "id": null,
    "metadata": {},
    "name": "HouseholdInvestmentsPageQuery",
    "operationKind": "query",
    "text": "query HouseholdInvestmentsPageQuery(\n  $instanceId: ID!\n) {\n  householdPortfolio(instanceId: $instanceId) {\n    problems\n    totals {\n      costBaseCents\n      investedCents\n      marketValueCents\n      unrealisedCents\n      unrealisedTaxableCents\n      realisedCents\n      incomeCents\n      totalReturnCents\n      totalReturnBps\n    }\n    groups {\n      ownerPersonIds\n      figures {\n        costBaseCents\n        investedCents\n        marketValueCents\n        unrealisedCents\n        totalReturnCents\n        totalReturnBps\n      }\n    }\n    holdings {\n      id\n      symbol\n      name\n      currency\n      ownerPersonIds\n      units\n      unitPrice\n      priceDate\n      problems\n      figures {\n        costBaseCents\n        investedCents\n        marketValueCents\n        unrealisedCents\n        totalReturnCents\n        totalReturnBps\n      }\n    }\n  }\n  householdPeople(instanceId: $instanceId, includeArchived: true) {\n    id\n    name\n    archived\n  }\n  householdAccounts(instanceId: $instanceId) {\n    id\n    name\n  }\n}\n"
  }
};
})();

(node as any).hash = "b7a8ddc238ddeab9e5340f89a3f99f84";

export default node;
