/**
 * @generated SignedSource<<aedbddb3374ff1ee0622f722d2db6ee5>>
 * @lightSyntaxTransform
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type NewTicketPageCreateUploadMutation$variables = {
  contentType: string;
  filename: string;
  instanceId: string;
};
export type NewTicketPageCreateUploadMutation$data = {
  readonly createNewTicketAttachmentUpload: {
    readonly key: string;
    readonly uploadUrl: string;
  };
};
export type NewTicketPageCreateUploadMutation = {
  response: NewTicketPageCreateUploadMutation$data;
  variables: NewTicketPageCreateUploadMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "contentType"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "filename"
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
        "name": "contentType",
        "variableName": "contentType"
      },
      {
        "kind": "Variable",
        "name": "filename",
        "variableName": "filename"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      }
    ],
    "concreteType": "AttachmentUpload",
    "kind": "LinkedField",
    "name": "createNewTicketAttachmentUpload",
    "plural": false,
    "selections": [
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "key",
        "storageKey": null
      },
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "uploadUrl",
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
      (v1/*:: as any*/),
      (v2/*:: as any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "NewTicketPageCreateUploadMutation",
    "selections": (v3/*:: as any*/),
    "type": "MutationRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": [
      (v2/*:: as any*/),
      (v1/*:: as any*/),
      (v0/*:: as any*/)
    ],
    "kind": "Operation",
    "name": "NewTicketPageCreateUploadMutation",
    "selections": (v3/*:: as any*/)
  },
  "params": {
    "cacheID": "ae04190639ce2d629cdbf0871e1cb8cb",
    "id": null,
    "metadata": {},
    "name": "NewTicketPageCreateUploadMutation",
    "operationKind": "mutation",
    "text": "mutation NewTicketPageCreateUploadMutation(\n  $instanceId: ID!\n  $filename: String!\n  $contentType: String!\n) {\n  createNewTicketAttachmentUpload(instanceId: $instanceId, filename: $filename, contentType: $contentType) {\n    key\n    uploadUrl\n  }\n}\n"
  }
};
})();

(node as any).hash = "e1fbcde18239cefbb752f7343d824448";

export default node;
