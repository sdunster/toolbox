/**
 * @generated SignedSource<<992c7450cc457800d5fb239d14c5cdc3>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdReviewPageInvoiceQuery$variables = {
  id: string;
};
export type HouseholdReviewPageInvoiceQuery$data = {
  readonly invoice: {
    readonly billTo: {
      readonly name: string;
    };
    readonly currency: string;
    readonly displayNumber: string | null | undefined;
    readonly id: string;
    readonly issueDate: string | null | undefined;
    readonly totalCents: number;
  } | null | undefined;
};
export type HouseholdReviewPageInvoiceQuery = {
  response: HouseholdReviewPageInvoiceQuery$data;
  variables: HouseholdReviewPageInvoiceQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = [
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "id"
  }
],
v1 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "id",
        "variableName": "id"
      }
    ],
    "concreteType": "Invoice",
    "kind": "LinkedField",
    "name": "invoice",
    "plural": false,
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
        "name": "displayNumber",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "issueDate",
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
        "concreteType": "InvoiceBillToInfo",
        "kind": "LinkedField",
        "name": "billTo",
        "plural": false,
        "selections": [
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "name",
            "storageKey": null
          }
        ],
        "storageKey": null
      }
    ],
    "storageKey": null
  }
];
return {
  "fragment": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdReviewPageInvoiceQuery",
    "selections": (v1/*: any*/),
    "type": "QueryRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdReviewPageInvoiceQuery",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "a6b045d1a99a876a758c441d0aca4f3d",
    "id": null,
    "metadata": {},
    "name": "HouseholdReviewPageInvoiceQuery",
    "operationKind": "query",
    "text": "query HouseholdReviewPageInvoiceQuery(\n  $id: ID!\n) {\n  invoice(id: $id) {\n    id\n    displayNumber\n    issueDate\n    totalCents\n    currency\n    billTo {\n      name\n    }\n  }\n}\n"
  }
};
})();

(node as any).hash = "a2f3ef8b66f1984fb649cebeb95b1a81";

export default node;
