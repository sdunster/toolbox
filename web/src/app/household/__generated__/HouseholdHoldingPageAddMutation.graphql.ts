/**
 * @generated SignedSource<<5fd73fd7e29b409754ee556abf9e20f8>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdHoldingEventKind = "BECAME_RESIDENT" | "BUY" | "CEASED_RESIDENT" | "COST_BASE_ADJUSTMENT" | "DIVIDEND" | "RETURN_OF_CAPITAL" | "SELL" | "SPLIT" | "%future added value";
export type HouseholdHoldingEventInput = {
  amountCents?: number | null | undefined;
  date: string;
  feesCents?: number | null | undefined;
  frankedCents?: number | null | undefined;
  frankingCreditCents?: number | null | undefined;
  fxRate?: string | null | undefined;
  kind: HouseholdHoldingEventKind;
  newUnits?: number | null | undefined;
  note?: string | null | undefined;
  oldUnits?: number | null | undefined;
  parcels?: ReadonlyArray<HouseholdParcelInput> | null | undefined;
  personIds?: ReadonlyArray<string> | null | undefined;
  taxWithheldCents?: number | null | undefined;
  unitPrice?: string | null | undefined;
  units?: string | null | undefined;
};
export type HouseholdParcelInput = {
  buyEventId: string;
  units: string;
};
export type HouseholdHoldingPageAddMutation$variables = {
  event: HouseholdHoldingEventInput;
  holdingId: string;
  instanceId: string;
};
export type HouseholdHoldingPageAddMutation$data = {
  readonly addHouseholdHoldingEvents: ReadonlyArray<{
    readonly id: string;
  }>;
};
export type HouseholdHoldingPageAddMutation = {
  response: HouseholdHoldingPageAddMutation$data;
  variables: HouseholdHoldingPageAddMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "event"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "holdingId"
},
v2 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v3 = [
  {
    "alias": null,
    "args": [
      {
        "items": [
          {
            "fields": [
              {
                "kind": "Variable",
                "name": "event",
                "variableName": "event"
              },
              {
                "kind": "Variable",
                "name": "holdingId",
                "variableName": "holdingId"
              }
            ],
            "kind": "ObjectValue",
            "name": "events.0"
          }
        ],
        "kind": "ListValue",
        "name": "events"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "addHouseholdHoldingEvents",
    "plural": true,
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
      (v1/*: any*/),
      (v2/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdHoldingPageAddMutation",
    "selections": (v3/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v2/*: any*/),
      (v1/*: any*/),
      (v0/*: any*/)
    ],
    "kind": "Operation",
    "name": "HouseholdHoldingPageAddMutation",
    "selections": (v3/*: any*/)
  },
  "params": {
    "cacheID": "76d0bc1d3ba85b40a232f783490c5963",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingPageAddMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingPageAddMutation(\n  $instanceId: ID!\n  $holdingId: ID!\n  $event: HouseholdHoldingEventInput!\n) {\n  addHouseholdHoldingEvents(instanceId: $instanceId, events: [{holdingId: $holdingId, event: $event}]) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "1e28a1dfb14ad8ae760bd4b071a6ff06";

export default node;
