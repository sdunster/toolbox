/**
 * @generated SignedSource<<20faa4ed63b3f4b6a8b7310fb8b7e6bf>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
import { FragmentRefs } from "relay-runtime";
export type HouseholdReviewPageReceiptsQuery$variables = {
  ids: ReadonlyArray<string>;
  instanceId: string;
};
export type HouseholdReviewPageReceiptsQuery$data = {
  readonly householdReceipts: ReadonlyArray<{
    readonly " $fragmentSpreads": FragmentRefs<"HouseholdReceiptList_receipts">;
  }>;
};
export type HouseholdReviewPageReceiptsQuery = {
  response: HouseholdReviewPageReceiptsQuery$data;
  variables: HouseholdReviewPageReceiptsQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "ids"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v2 = [
  {
    "kind": "Variable",
    "name": "instanceId",
    "variableName": "instanceId"
  },
  {
    "kind": "Variable",
    "name": "txnIds",
    "variableName": "ids"
  }
];
return {
  "fragment": {
    "argumentDefinitions": [
      (v0/*: any*/),
      (v1/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdReviewPageReceiptsQuery",
    "selections": [
      {
        "alias": null,
        "args": (v2/*: any*/),
        "concreteType": "HouseholdReceipt",
        "kind": "LinkedField",
        "name": "householdReceipts",
        "plural": true,
        "selections": [
          {
            "args": null,
            "kind": "FragmentSpread",
            "name": "HouseholdReceiptList_receipts"
          }
        ],
        "storageKey": null
      }
    ],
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
    "name": "HouseholdReviewPageReceiptsQuery",
    "selections": [
      {
        "alias": null,
        "args": (v2/*: any*/),
        "concreteType": "HouseholdReceipt",
        "kind": "LinkedField",
        "name": "householdReceipts",
        "plural": true,
        "selections": [
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "id",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "hasFile",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "filename",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "text",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "merchantName",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "purchasedOn",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "totalCents",
            "storageKey": null
          },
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
            "concreteType": "HouseholdReceiptItem",
            "kind": "LinkedField",
            "name": "items",
            "plural": true,
            "selections": [
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "line",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "kind",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "name",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "quantity",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "unit",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "amountCents",
                "storageKey": null
              }
            ],
            "storageKey": null
          }
        ],
        "storageKey": null
      }
    ]
  },
  "params": {
    "cacheID": "de6a1947d80465e11a0fceb13c33b036",
    "id": null,
    "metadata": {},
    "name": "HouseholdReviewPageReceiptsQuery",
    "operationKind": "query",
    "text": "query HouseholdReviewPageReceiptsQuery(\n  $instanceId: ID!\n  $ids: [ID!]!\n) {\n  householdReceipts(instanceId: $instanceId, txnIds: $ids) {\n    ...HouseholdReceiptList_receipts\n    id\n  }\n}\n\nfragment HouseholdReceiptList_receipts on HouseholdReceipt {\n  id\n  hasFile\n  filename\n  text\n  merchantName\n  purchasedOn\n  totalCents\n  currency\n  items {\n    line\n    kind\n    name\n    quantity\n    unit\n    amountCents\n  }\n}\n"
  }
};
})();

(node as any).hash = "51e17fa956864d657aa0db10b8e1fc69";

export default node;
