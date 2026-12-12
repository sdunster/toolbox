/**
 * @generated SignedSource<<7c91c3d0cf264a37ae4dbbb2809c1943>>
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
export type HouseholdHoldingPageUpdateMutation$variables = {
  event: HouseholdHoldingEventInput;
  eventId: string;
  holdingId: string;
};
export type HouseholdHoldingPageUpdateMutation$data = {
  readonly updateHouseholdHoldingEvent: {
    readonly id: string;
  };
};
export type HouseholdHoldingPageUpdateMutation = {
  response: HouseholdHoldingPageUpdateMutation$data;
  variables: HouseholdHoldingPageUpdateMutation$variables;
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
  "name": "eventId"
},
v2 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "holdingId"
},
v3 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "event",
        "variableName": "event"
      },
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
    "name": "updateHouseholdHoldingEvent",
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
      (v1/*: any*/),
      (v2/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdHoldingPageUpdateMutation",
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
    "name": "HouseholdHoldingPageUpdateMutation",
    "selections": (v3/*: any*/)
  },
  "params": {
    "cacheID": "9af5873a7c384cdd96b81917d78c2126",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingPageUpdateMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingPageUpdateMutation(\n  $holdingId: ID!\n  $eventId: ID!\n  $event: HouseholdHoldingEventInput!\n) {\n  updateHouseholdHoldingEvent(holdingId: $holdingId, eventId: $eventId, event: $event) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "1b924ca0a8fe13a9368ed4fc648f1ba4";

export default node;
