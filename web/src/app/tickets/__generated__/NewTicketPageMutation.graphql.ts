/**
 * @generated SignedSource<<ae3a8bfb3fcfa5505f1c65c71dcd1f1b>>
 * @lightSyntaxTransform
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type OpenTicketInput = {
  attachmentKeys?: ReadonlyArray<string>;
  body: string;
  cc?: ReadonlyArray<string>;
  subject: string;
  to: ReadonlyArray<string>;
};
export type NewTicketPageMutation$variables = {
  input: OpenTicketInput;
  instanceId: string;
};
export type NewTicketPageMutation$data = {
  readonly openTicket: {
    readonly ticket: {
      readonly id: string;
    };
  };
};
export type NewTicketPageMutation = {
  response: NewTicketPageMutation$data;
  variables: NewTicketPageMutation$variables;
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
    "concreteType": "OpenedTicket",
    "kind": "LinkedField",
    "name": "openTicket",
    "plural": false,
    "selections": [
      {
        "alias": null,
        "args": null,
        "concreteType": "Ticket",
        "kind": "LinkedField",
        "name": "ticket",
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
    ],
    "storageKey": null
  }
];
return {
  "fragment": {
    "argumentDefinitions": [
      (v0/*:: as any*/),
      (v1/*:: as any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "NewTicketPageMutation",
    "selections": (v2/*:: as any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v1/*:: as any*/),
      (v0/*:: as any*/)
    ],
    "kind": "Operation",
    "name": "NewTicketPageMutation",
    "selections": (v2/*:: as any*/)
  },
  "params": {
    "cacheID": "06ceb4d7c3b51fabee8d47e9d55974c1",
    "id": null,
    "metadata": {},
    "name": "NewTicketPageMutation",
    "operationKind": "mutation",
    "text": "mutation NewTicketPageMutation(\n  $instanceId: ID!\n  $input: OpenTicketInput!\n) {\n  openTicket(instanceId: $instanceId, input: $input) {\n    ticket {\n      id\n    }\n  }\n}\n"
  }
};
})();

(node as any).hash = "ebecd1a2e9648ff86f9ed3d9897a944c";

export default node;
