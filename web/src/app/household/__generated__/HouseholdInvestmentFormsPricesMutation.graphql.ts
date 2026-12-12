/**
 * @generated SignedSource<<0590048dfbfbcd5c52b1a71fadd9227d>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdPriceInput = {
  date: string;
  symbol: string;
  unitPrice: string;
};
export type HouseholdInvestmentFormsPricesMutation$variables = {
  instanceId: string;
  prices: ReadonlyArray<HouseholdPriceInput>;
};
export type HouseholdInvestmentFormsPricesMutation$data = {
  readonly setHouseholdPrices: ReadonlyArray<{
    readonly id: string;
  }>;
};
export type HouseholdInvestmentFormsPricesMutation = {
  response: HouseholdInvestmentFormsPricesMutation$data;
  variables: HouseholdInvestmentFormsPricesMutation$variables;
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
    "name": "prices"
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
        "name": "prices",
        "variableName": "prices"
      }
    ],
    "concreteType": "HouseholdHoldingInfo",
    "kind": "LinkedField",
    "name": "setHouseholdPrices",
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
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdInvestmentFormsPricesMutation",
    "selections": (v1/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdInvestmentFormsPricesMutation",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "c52d1fa00116279e72805c379a49ff8d",
    "id": null,
    "metadata": {},
    "name": "HouseholdInvestmentFormsPricesMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdInvestmentFormsPricesMutation(\n  $instanceId: ID!\n  $prices: [HouseholdPriceInput!]!\n) {\n  setHouseholdPrices(instanceId: $instanceId, prices: $prices) {\n    id\n  }\n}\n"
  }
};
})();

(node as any).hash = "a8c3238c7f2cbaba9bd7b3d20fac380c";

export default node;
