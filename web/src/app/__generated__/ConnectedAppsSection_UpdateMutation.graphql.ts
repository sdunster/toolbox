/**
 * @generated SignedSource<<3ddb108280b8a01304d13c34f9383f68>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type ConnectedAppsSection_UpdateMutation$variables = {
  id: string;
  instanceIds?: ReadonlyArray<string> | null | undefined;
  readOnly: boolean;
};
export type ConnectedAppsSection_UpdateMutation$data = {
  readonly updateOauthGrant: {
    readonly id: string;
    readonly instanceIds: ReadonlyArray<string> | null | undefined;
    readonly readOnly: boolean;
  };
};
export type ConnectedAppsSection_UpdateMutation = {
  response: ConnectedAppsSection_UpdateMutation$data;
  variables: ConnectedAppsSection_UpdateMutation$variables;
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
    "name": "instanceIds"
  },
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "readOnly"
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
        "name": "instanceIds",
        "variableName": "instanceIds"
      },
      {
        "kind": "Variable",
        "name": "readOnly",
        "variableName": "readOnly"
      }
    ],
    "concreteType": "OauthGrant",
    "kind": "LinkedField",
    "name": "updateOauthGrant",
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
        "name": "instanceIds",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "readOnly",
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
    "name": "ConnectedAppsSection_UpdateMutation",
    "selections": (v1/*: any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "ConnectedAppsSection_UpdateMutation",
    "selections": (v1/*: any*/)
  },
  "params": {
    "cacheID": "ddd4f490107da801d3de226f6ae1006e",
    "id": null,
    "metadata": {},
    "name": "ConnectedAppsSection_UpdateMutation",
    "operationKind": "mutation",
    "text": "mutation ConnectedAppsSection_UpdateMutation(\n  $id: ID!\n  $instanceIds: [ID!]\n  $readOnly: Boolean!\n) {\n  updateOauthGrant(id: $id, instanceIds: $instanceIds, readOnly: $readOnly) {\n    id\n    instanceIds\n    readOnly\n  }\n}\n"
  }
};
})();

(node as any).hash = "0ff59507f43961475fc1174b57e23eaa";

export default node;
