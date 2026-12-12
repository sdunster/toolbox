/**
 * @generated SignedSource<<1a5b92507ead0fb894954e15c1d70701>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdHoldingPageDeleteMutation$variables = {
  id: string;
};
export type HouseholdHoldingPageDeleteMutation$data = {
  readonly deleteHouseholdHolding: string;
};
export type HouseholdHoldingPageDeleteMutation = {
  response: HouseholdHoldingPageDeleteMutation$data;
  variables: HouseholdHoldingPageDeleteMutation$variables;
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
    "kind": "ScalarField",
    "name": "deleteHouseholdHolding",
    "storageKey": null
  }
];
return {
  "fragment": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdHoldingPageDeleteMutation",
    "selections": (v1/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdHoldingPageDeleteMutation",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "310a7d80ff5fc3e9e6cfa7bea2efa13d",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingPageDeleteMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingPageDeleteMutation(\n  $id: ID!\n) {\n  deleteHouseholdHolding(id: $id)\n}\n"
  }
};
})();

(node as any).hash = "de5cf23a37a72a5b86d9af1b0d6f4573";

export default node;
