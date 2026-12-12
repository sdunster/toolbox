/**
 * @generated SignedSource<<bd0e8201838a902a0947a3ce9d2d3254>>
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
export type HouseholdHoldingFormUpdateMutation$variables = {
  id: string;
  input: HouseholdHoldingInput;
};
export type HouseholdHoldingFormUpdateMutation$data = {
  readonly updateHouseholdHolding: {
    readonly accountId: string | null | undefined;
    readonly currency: string;
    readonly id: string;
    readonly name: string;
    readonly notes: string | null | undefined;
    readonly ownerPersonIds: ReadonlyArray<string>;
    readonly priceDate: string | null | undefined;
    readonly symbol: string;
    readonly unitPrice: string | null | undefined;
  };
};
export type HouseholdHoldingFormUpdateMutation = {
  response: HouseholdHoldingFormUpdateMutation$data;
  variables: HouseholdHoldingFormUpdateMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = [
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "id"
  },
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "input"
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
      },
      {
        "kind": "Variable",
        "name": "input",
        "variableName": "input"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "updateHouseholdHolding",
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
        "name": "symbol",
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
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "unitPrice",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "priceDate",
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
    "name": "HouseholdHoldingFormUpdateMutation",
    "selections": (v1/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdHoldingFormUpdateMutation",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "c28006aaacd2b7b638f610ea414af762",
    "id": null,
    "metadata": {},
    "name": "HouseholdHoldingFormUpdateMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdHoldingFormUpdateMutation(\n  $id: ID!\n  $input: HouseholdHoldingInput!\n) {\n  updateHouseholdHolding(id: $id, input: $input) {\n    id\n    symbol\n    name\n    currency\n    ownerPersonIds\n    accountId\n    notes\n    unitPrice\n    priceDate\n  }\n}\n"
  }
};
})();

(node as any).hash = "898bf105014285ad3543806f4c43263b";

export default node;
