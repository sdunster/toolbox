/**
 * @generated SignedSource<<14850f91353ef7cff72ca320b660564c>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdReceiptListFileQuery$variables = {
  instanceId: string;
  receiptId: string;
};
export type HouseholdReceiptListFileQuery$data = {
  readonly householdReceiptFile: {
    readonly url: string;
  };
};
export type HouseholdReceiptListFileQuery = {
  response: HouseholdReceiptListFileQuery$data;
  variables: HouseholdReceiptListFileQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = [
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "instanceId"
  },
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "receiptId"
  }
],
v1 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      },
      {
        "kind": "Variable",
        "name": "receiptId",
        "variableName": "receiptId"
      }
    ],
    "concreteType": "HouseholdReceiptFile",
    "kind": "LinkedField",
    "name": "householdReceiptFile",
    "plural": false,
    "selections": [
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "url",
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
    "name": "HouseholdReceiptListFileQuery",
    "selections": (v1/*: any*/),
    "type": "QueryRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdReceiptListFileQuery",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "07f7aded4bd8c978cb72241b439b7132",
    "id": null,
    "metadata": {},
    "name": "HouseholdReceiptListFileQuery",
    "operationKind": "query",
    "text": "query HouseholdReceiptListFileQuery(\n  $instanceId: ID!\n  $receiptId: ID!\n) {\n  householdReceiptFile(instanceId: $instanceId, receiptId: $receiptId) {\n    url\n  }\n}\n"
  }
};
})();

(node as any).hash = "30981843604739c6ec54e31991069915";

export default node;
