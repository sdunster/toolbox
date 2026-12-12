/**
 * @generated SignedSource<<3293e90798324ca9c00612775c4dd92a>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdHoldingInput = {
  accountId?: string | null | undefined;
  currency?: string | null | undefined;
  name: string;
  notes?: string | null | undefined;
  ownerPersonIds: ReadonlyArray<string>;
  symbol: string;
};
export type HouseholdHoldingFormCreateMutation$variables = {
  input: HouseholdHoldingInput;
  instanceId: string;
};
export type HouseholdHoldingFormCreateMutation$data = {
  readonly createHouseholdHolding: {
    readonly id: string;
  };
};
export type HouseholdHoldingFormCreateMutation = {
  response: HouseholdHoldingFormCreateMutation$data;
  variables: HouseholdHoldingFormCreateMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "input"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v2 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "input",
        "variableName": "input"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "createHouseholdHolding",
    "plural": false,
    "selections": [
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "id",
        "storageKey": null
      }
    ],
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
    "metadata": null,
    "name": "HouseholdHoldingFormCreateMutation",
    "selections": (v2/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v1/*: any*/),
      (v0/*: any*/)
    ],
    "kind": "Operation",
    "name": "HouseholdHoldingFormCreateMutation",
    "selections": (v2/*: any*/)
  },
  "params": {
    "cacheID": "907a1cd8c9fb4c296e8a2bc3b81ccda8",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingFormCreateMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingFormCreateMutation(\n  $instanceId: ID!\n  $input: HouseholdHoldingInput!\n) {\n  createHouseholdHolding(instanceId: $instanceId, input: $input) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "ba593813e4b4573ff0cccdfd05cbb174";

export default node;
