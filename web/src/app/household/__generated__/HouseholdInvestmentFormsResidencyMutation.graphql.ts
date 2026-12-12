/**
 * @generated SignedSource<<70a07c1a239dc63246c0394ef9d66faf>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdHoldingEventKind = "BECAME_RESIDENT" | "BUY" | "CEASED_RESIDENT" | "COST_BASE_ADJUSTMENT" | "DIVIDEND" | "RETURN_OF_CAPITAL" | "SELL" | "SPLIT" | "%future added value";
export type HouseholdNewHoldingEventInput = {
  event: HouseholdHoldingEventInput;
  holdingId: string;
};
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
export type HouseholdInvestmentFormsResidencyMutation$variables = {
  events: ReadonlyArray<HouseholdNewHoldingEventInput>;
  instanceId: string;
};
export type HouseholdInvestmentFormsResidencyMutation$data = {
  readonly addHouseholdHoldingEvents: ReadonlyArray<{
    readonly id: string;
  }>;
};
export type HouseholdInvestmentFormsResidencyMutation = {
  response: HouseholdInvestmentFormsResidencyMutation$data;
  variables: HouseholdInvestmentFormsResidencyMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "events"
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
        "name": "events",
        "variableName": "events"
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
      (v1/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdInvestmentFormsResidencyMutation",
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
    "name": "HouseholdInvestmentFormsResidencyMutation",
    "selections": (v2/*: any*/)
  },
  "params": {
    "cacheID": "3df1bd1f4425ffa6804a47de8625dc10",
    "id": null,
    "metadata": {},
    "name": "HouseholdInvestmentFormsResidencyMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdInvestmentFormsResidencyMutation(\n  $instanceId: ID!\n  $events: [HouseholdNewHoldingEventInput!]!\n) {\n  addHouseholdHoldingEvents(instanceId: $instanceId, events: $events) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "c3c7db1986078231f5c70030975c10b8";

export default node;
