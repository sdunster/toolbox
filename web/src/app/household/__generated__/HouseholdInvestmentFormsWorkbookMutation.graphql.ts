/**
 * @generated SignedSource<<42dccb8ca461a428b0d2153f1f12705a>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdInvestmentFormsWorkbookMutation$variables = {
  financialYear: number;
  instanceId: string;
  personId?: string | null | undefined;
};
export type HouseholdInvestmentFormsWorkbookMutation$data = {
  readonly downloadHouseholdInvestmentWorkbook: string;
};
export type HouseholdInvestmentFormsWorkbookMutation = {
  response: HouseholdInvestmentFormsWorkbookMutation$data;
  variables: HouseholdInvestmentFormsWorkbookMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "financialYear"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v2 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "personId"
},
v3 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "financialYear",
        "variableName": "financialYear"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      },
      {
        "kind": "Variable",
        "name": "personId",
        "variableName": "personId"
      }
    ],
    "kind": "ScalarField",
    "name": "downloadHouseholdInvestmentWorkbook",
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
    "name": "HouseholdInvestmentFormsWorkbookMutation",
    "selections": (v3/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v1/*: any*/),
      (v0/*: any*/),
      (v2/*: any*/)
    ],
    "kind": "Operation",
    "name": "HouseholdInvestmentFormsWorkbookMutation",
    "selections": (v3/*: any*/)
  },
  "params": {
    "cacheID": "67d661ba1bdef167a1e9dde2f95e7281",
    "id": null,
    "metadata": {},
    "name": "HouseholdInvestmentFormsWorkbookMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdInvestmentFormsWorkbookMutation(\n  $instanceId: ID!\n  $financialYear: Int!\n  $personId: ID\n) {\n  downloadHouseholdInvestmentWorkbook(instanceId: $instanceId, financialYear: $financialYear, personId: $personId)\n}\n"
  }
};
})();

(node as any).hash = "f4626f1b5ad302131913b9b0fc1e6ba3";

export default node;
