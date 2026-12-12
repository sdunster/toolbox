/**
 * @generated SignedSource<<2ea4cb2abb32f83efdec2358bdf55f81>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdGainTreatment = "DISCOUNT" | "FOREIGN_RESIDENT" | "LOSS" | "NO_DISCOUNT" | "%future added value";
export type HouseholdHoldingEventKind = "BECAME_RESIDENT" | "BUY" | "CEASED_RESIDENT" | "COST_BASE_ADJUSTMENT" | "DIVIDEND" | "RETURN_OF_CAPITAL" | "SELL" | "SPLIT" | "%future added value";
export type HouseholdHoldingPageQuery$variables = {
  id: string;
  instanceId: string;
};
export type HouseholdHoldingPageQuery$data = {
  readonly householdAccounts: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdHolding: {
    readonly accountId: string | null | undefined;
    readonly annualisedReturnBps: number | null | undefined;
    readonly currency: string;
    readonly events: ReadonlyArray<{
      readonly amountCents: number | null | undefined;
      readonly date: string;
      readonly feesCents: number | null | undefined;
      readonly frankedCents: number | null | undefined;
      readonly frankingCreditCents: number | null | undefined;
      readonly fxRate: string | null | undefined;
      readonly id: string;
      readonly kind: HouseholdHoldingEventKind;
      readonly newUnits: number | null | undefined;
      readonly note: string | null | undefined;
      readonly oldUnits: number | null | undefined;
      readonly parcels: ReadonlyArray<{
        readonly buyEventId: string;
        readonly units: string;
      }>;
      readonly personIds: ReadonlyArray<string>;
      readonly taxWithheldCents: number | null | undefined;
      readonly unitPrice: string | null | undefined;
      readonly units: string | null | undefined;
    }>;
    readonly figures: {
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
    readonly gains: ReadonlyArray<{
      readonly acquired: string;
      readonly costBaseCents: number;
      readonly date: string;
      readonly eventId: string;
      readonly gainCents: number;
      readonly ownerCount: number;
      readonly personId: string;
      readonly proceedsCents: number;
      readonly treatment: HouseholdGainTreatment;
      readonly units: string;
    }>;
    readonly id: string;
    readonly name: string;
    readonly notes: string | null | undefined;
    readonly ownerPersonIds: ReadonlyArray<string>;
    readonly parcels: ReadonlyArray<{
      readonly bought: string;
      readonly buyEventId: string;
      readonly costBaseCents: number;
      readonly owners: ReadonlyArray<{
        readonly acquired: string;
        readonly costBaseCents: number;
        readonly heldTwelveMonths: boolean;
        readonly personId: string;
      }>;
      readonly units: string;
    }>;
    readonly priceDate: string | null | undefined;
    readonly problems: ReadonlyArray<string>;
    readonly symbol: string;
    readonly unitPrice: string | null | undefined;
    readonly units: string;
  } | null | undefined;
  readonly householdPeople: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
};
export type HouseholdHoldingPageQuery = {
  response: HouseholdHoldingPageQuery$data;
  variables: HouseholdHoldingPageQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "id"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v2 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "id",
  "storageKey": null
},
v3 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "name",
  "storageKey": null
},
v4 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "units",
  "storageKey": null
},
v5 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "unitPrice",
  "storageKey": null
},
v6 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "costBaseCents",
  "storageKey": null
},
v7 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "buyEventId",
  "storageKey": null
},
v8 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "personId",
  "storageKey": null
},
v9 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "acquired",
  "storageKey": null
},
v10 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "date",
  "storageKey": null
},
v11 = {
  "kind": "Variable",
  "name": "instanceId",
  "variableName": "instanceId"
},
v12 = [
  (v2/*: any*/),
  (v3/*: any*/)
],
v13 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "id",
        "variableName": "id"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "householdHolding",
    "plural": false,
    "selections": [
      (v2/*: any*/),
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "symbol",
        "storageKey": null
      },
      (v3/*: any*/),
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "currency",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "ownerPersonIds",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "accountId",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "notes",
        "storageKey": null
      },
      (v4/*: any*/),
      (v5/*: any*/),
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "priceDate",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "annualisedReturnBps",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "problems",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdReturnFigures",
        "kind": "LinkedField",
        "name": "figures",
        "plural": false,
        "selections": [
          (v6/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "investedCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "marketValueCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "unrealisedCents",
            "storageKey": null
          },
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
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "totalReturnCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "totalReturnBps",
            "storageKey": null
          }
        ],
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdParcel",
        "kind": "LinkedField",
        "name": "parcels",
        "plural": true,
        "selections": [
          (v7/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "bought",
            "storageKey": null
          },
          (v4/*: any*/),
          (v6/*: any*/),
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdParcelOwner",
            "kind": "LinkedField",
            "name": "owners",
            "plural": true,
            "selections": [
              (v8/*: any*/),
              (v9/*: any*/),
              (v6/*: any*/),
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "heldTwelveMonths",
                "storageKey": null
              }
            ],
            "storageKey": null
          }
        ],
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdGain",
        "kind": "LinkedField",
        "name": "gains",
        "plural": true,
        "selections": [
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "eventId",
            "storageKey": null
          },
          (v8/*: any*/),
          (v10/*: any*/),
          (v9/*: any*/),
          (v4/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "ownerCount",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "proceedsCents",
            "storageKey": null
          },
          (v6/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "gainCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "treatment",
            "storageKey": null
          }
        ],
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdHoldingEvent",
        "kind": "LinkedField",
        "name": "events",
        "plural": true,
        "selections": [
          (v2/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "kind",
            "storageKey": null
          },
          (v10/*: any*/),
          (v4/*: any*/),
          (v5/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "amountCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "feesCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdParcelPick",
            "kind": "LinkedField",
            "name": "parcels",
            "plural": true,
            "selections": [
              (v7/*: any*/),
              (v4/*: any*/)
            ],
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "newUnits",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "oldUnits",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "personIds",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "frankedCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "frankingCreditCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "taxWithheldCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "fxRate",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "note",
            "storageKey": null
          }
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
      (v11/*: any*/)
    ],
    "concreteType": "HouseholdPerson",
    "kind": "LinkedField",
    "name": "householdPeople",
    "plural": true,
    "selections": (v12/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": [
      {
        "kind": "Literal",
        "name": "includeClosed",
        "value": true
      },
      (v11/*: any*/)
    ],
    "concreteType": "HouseholdAccount",
    "kind": "LinkedField",
    "name": "householdAccounts",
    "plural": true,
    "selections": (v12/*: any*/),
    "storageKey": null
  }
];
return {
  "fragment": {
    "argumentDefinitions": [
      (v0/*: any*/),
      (v1/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": {
      "throwOnFieldError": true
    },
    "name": "HouseholdHoldingPageQuery",
    "selections": (v13/*: any*/),
    "type": "QueryRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v1/*: any*/),
      (v0/*: any*/)
    ],
    "kind": "Operation",
    "name": "HouseholdHoldingPageQuery",
    "selections": (v13/*: any*/)
  },
  "params": {
    "cacheID": "7107b69e68b1fb680625fa2ed322bf2b",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingPageQuery",
    "operationKind": "query",
    "text": "query HouseholdHoldingPageQuery(\n  $instanceId: ID!\n  $id: ID!\n) {\n  householdHolding(id: $id) {\n    id\n    symbol\n    name\n    currency\n    ownerPersonIds\n    accountId\n    notes\n    units\n    unitPrice\n    priceDate\n    annualisedReturnBps\n    problems\n    figures {\n      costBaseCents\n      investedCents\n      marketValueCents\n      unrealisedCents\n      unrealisedTaxableCents\n      realisedCents\n      incomeCents\n      totalReturnCents\n      totalReturnBps\n    }\n    parcels {\n      buyEventId\n      bought\n      units\n      costBaseCents\n      owners {\n        personId\n        acquired\n        costBaseCents\n        heldTwelveMonths\n      }\n    }\n    gains {\n      eventId\n      personId\n      date\n      acquired\n      units\n      ownerCount\n      proceedsCents\n      costBaseCents\n      gainCents\n      treatment\n    }\n    events {\n      id\n      kind\n      date\n      units\n      unitPrice\n      amountCents\n      feesCents\n      parcels {\n        buyEventId\n        units\n      }\n      newUnits\n      oldUnits\n      personIds\n      frankedCents\n      frankingCreditCents\n      taxWithheldCents\n      fxRate\n      note\n    }\n  }\n  householdPeople(instanceId: $instanceId, includeArchived: true) {\n    id\n    name\n  }\n  householdAccounts(instanceId: $instanceId, includeClosed: true) {\n    id\n    name\n  }\n}\n"
  }
};
})();

(node as any).hash = "7d17d45679fc1a2fee71e2f0a8be4040";

export default node;
