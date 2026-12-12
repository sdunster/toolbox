/**
 * @generated SignedSource<<512e4308f045c96feaf3f22e85cb23cd>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdHoldingPageRemoveMutation$variables = {
  eventId: string;
  holdingId: string;
};
export type HouseholdHoldingPageRemoveMutation$data = {
  readonly removeHouseholdHoldingEvent: {
    readonly id: string;
  };
};
export type HouseholdHoldingPageRemoveMutation = {
  response: HouseholdHoldingPageRemoveMutation$data;
  variables: HouseholdHoldingPageRemoveMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "eventId"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "holdingId"
},
v2 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "eventId",
        "variableName": "eventId"
      },
      {
        "kind": "Variable",
        "name": "holdingId",
        "variableName": "holdingId"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "removeHouseholdHoldingEvent",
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
    "name": "HouseholdHoldingPageRemoveMutation",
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
    "name": "HouseholdHoldingPageRemoveMutation",
    "selections": (v2/*: any*/)
  },
  "params": {
    "cacheID": "8ed1078d4f2ead4394fcad685a994f3c",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingPageRemoveMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingPageRemoveMutation(\n  $holdingId: ID!\n  $eventId: ID!\n) {\n  removeHouseholdHoldingEvent(holdingId: $holdingId, eventId: $eventId) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "853785ab88c45b3e459cf806b2c988b1";

export default node;
