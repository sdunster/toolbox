/**
 * @generated SignedSource<<cd8c6e92fd1aab49455a018f48a88847>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type ReportBasisType = "ACCRUAL" | "CASH" | "%future added value";
export type TaxWorkbookCardMutation$variables = {
  basis: ReportBasisType;
  financialYear: number;
  instanceId: string;
};
export type TaxWorkbookCardMutation$data = {
  readonly downloadTaxWorkbook: string;
};
export type TaxWorkbookCardMutation = {
  response: TaxWorkbookCardMutation$data;
  variables: TaxWorkbookCardMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "basis"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "financialYear"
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
        "kind": "Variable",
        "name": "basis",
        "variableName": "basis"
      },
      {
        "kind": "Variable",
        "name": "financialYear",
        "variableName": "financialYear"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      }
    ],
    "kind": "ScalarField",
    "name": "downloadTaxWorkbook",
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
    "name": "TaxWorkbookCardMutation",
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
    "name": "TaxWorkbookCardMutation",
    "selections": (v3/*: any*/)
  },
  "params": {
    "cacheID": "102395c6836f805f953db6ebbee511a3",
    "id": null,
    "metadata": {},
    "name": "TaxWorkbookCardMutation",
    "operationKind": "mutation",
    "text": "mutation TaxWorkbookCardMutation(\n  $instanceId: ID!\n  $financialYear: Int!\n  $basis: ReportBasisType!\n) {\n  downloadTaxWorkbook(instanceId: $instanceId, financialYear: $financialYear, basis: $basis)\n}\n"
  }
};
})();

(node as any).hash = "9517df5c22d7e8a1c01567daf31e6a42";

export default node;
