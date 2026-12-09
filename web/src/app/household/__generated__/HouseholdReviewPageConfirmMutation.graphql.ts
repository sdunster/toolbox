/**
 * @generated SignedSource<<fbad44f28204692e8d38120dcc96dbbd>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdEnrichmentField = "AUD_AMOUNT" | "BENEFICIARY" | "BUSINESS" | "CATEGORY" | "ESSENTIAL" | "EVENT" | "FINANCE" | "KIND" | "MERCHANT" | "REFUND" | "SPLITS" | "SPREAD" | "TAGS" | "TRANSFER" | "%future added value";
export type HouseholdEnrichmentSource = "HUMAN" | "LLM" | "RULE" | "%future added value";
export type HouseholdFinanceLinkKind = "EXPENSE" | "INVOICE_PAYMENT" | "%future added value";
export type HouseholdTxnKind = "FEE" | "INCOME" | "INTEREST" | "INVESTMENT" | "NOTICE" | "REFUND" | "SPEND" | "TAX" | "TRANSFER" | "%future added value";
export type HouseholdEnrichmentConfirmation = {
  beneficiaryPersonId?: string | null | undefined;
  business?: boolean | null | undefined;
  category?: string | null | undefined;
  clear?: ReadonlyArray<HouseholdEnrichmentField>;
  essential?: boolean | null | undefined;
  eventId?: string | null | undefined;
  kind?: HouseholdTxnKind | null | undefined;
  merchantId?: string | null | undefined;
  spread?: HouseholdSpreadInput | null | undefined;
  tags?: ReadonlyArray<string> | null | undefined;
  txnId: string;
};
export type HouseholdSpreadInput = {
  backward?: boolean | null | undefined;
  from?: string | null | undefined;
  months?: number | null | undefined;
  to?: string | null | undefined;
};
export type HouseholdReviewPageConfirmMutation$variables = {
  confirmations: ReadonlyArray<HouseholdEnrichmentConfirmation>;
  instanceId: string;
};
export type HouseholdReviewPageConfirmMutation$data = {
  readonly confirmHouseholdEnrichment: ReadonlyArray<{
    readonly transaction: {
      readonly accountId: string | null | undefined;
      readonly amountCents: number;
      readonly audCents: number | null | undefined;
      readonly balanceAfterCents: number | null | undefined;
      readonly bankCategory: string | null | undefined;
      readonly bankMerchant: string | null | undefined;
      readonly bankTxnType: string | null | undefined;
      readonly beneficiaryPersonId: string | null | undefined;
      readonly business: boolean | null | undefined;
      readonly category: string | null | undefined;
      readonly currency: string;
      readonly description: string;
      readonly essential: boolean | null | undefined;
      readonly eventId: string | null | undefined;
      readonly financeLink: {
        readonly kind: HouseholdFinanceLinkKind;
        readonly recordId: string;
      } | null | undefined;
      readonly followUp: {
        readonly flaggedAt: number;
        readonly note: string | null | undefined;
      } | null | undefined;
      readonly id: string;
      readonly kind: HouseholdTxnKind | null | undefined;
      readonly merchantId: string | null | undefined;
      readonly postedDate: string;
      readonly provenance: ReadonlyArray<{
        readonly confidence: number;
        readonly confirmed: boolean;
        readonly field: HouseholdEnrichmentField;
        readonly source: HouseholdEnrichmentSource;
      }>;
      readonly refundOfTxnId: string | null | undefined;
      readonly refundedByTxnIds: ReadonlyArray<string>;
      readonly splits: ReadonlyArray<{
        readonly amountCents: number;
        readonly business: boolean | null | undefined;
        readonly category: string | null | undefined;
        readonly note: string | null | undefined;
      }>;
      readonly spread: {
        readonly from: string;
        readonly to: string;
      } | null | undefined;
      readonly tags: ReadonlyArray<string>;
      readonly transferTxnId: string | null | undefined;
    };
  }>;
};
export type HouseholdReviewPageConfirmMutation = {
  response: HouseholdReviewPageConfirmMutation$data;
  variables: HouseholdReviewPageConfirmMutation$variables;
};

const node: ConcreteRequest = (function(){
var v0 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "confirmations"
},
v1 = {
  "defaultValue": null,
  "kind": "LocalArgument",
  "name": "instanceId"
},
v2 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "amountCents",
  "storageKey": null
},
v3 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "kind",
  "storageKey": null
},
v4 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "category",
  "storageKey": null
},
v5 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "business",
  "storageKey": null
},
v6 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "note",
  "storageKey": null
},
v7 = [
  {
    "alias": null,
    "args": [
      {
        "kind": "Variable",
        "name": "confirmations",
        "variableName": "confirmations"
      },
      {
        "kind": "Variable",
        "name": "instanceId",
        "variableName": "instanceId"
      }
    ],
    "concreteType": "HouseholdEnrichmentResult",
    "kind": "LinkedField",
    "name": "confirmHouseholdEnrichment",
    "plural": true,
    "selections": [
      {
        "alias": null,
        "args": null,
        "concreteType": "HouseholdTransaction",
        "kind": "LinkedField",
        "name": "transaction",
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
            "name": "accountId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "postedDate",
            "storageKey": null
          },
          (v2/*: any*/),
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
            "name": "description",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "balanceAfterCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "bankTxnType",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "bankCategory",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "bankMerchant",
            "storageKey": null
          },
          (v3/*: any*/),
          (v4/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "merchantId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "tags",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "beneficiaryPersonId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "essential",
            "storageKey": null
          },
          (v5/*: any*/),
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "eventId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdSpread",
            "kind": "LinkedField",
            "name": "spread",
            "plural": false,
            "selections": [
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "from",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "to",
                "storageKey": null
              }
            ],
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "audCents",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "transferTxnId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "refundOfTxnId",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "kind": "ScalarField",
            "name": "refundedByTxnIds",
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdTxnSplit",
            "kind": "LinkedField",
            "name": "splits",
            "plural": true,
            "selections": [
              (v2/*: any*/),
              (v6/*: any*/),
              (v4/*: any*/),
              (v5/*: any*/)
            ],
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdFinanceLink",
            "kind": "LinkedField",
            "name": "financeLink",
            "plural": false,
            "selections": [
              (v3/*: any*/),
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "recordId",
                "storageKey": null
              }
            ],
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdFieldProvenance",
            "kind": "LinkedField",
            "name": "provenance",
            "plural": true,
            "selections": [
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "field",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "source",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "confidence",
                "storageKey": null
              },
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "confirmed",
                "storageKey": null
              }
            ],
            "storageKey": null
          },
          {
            "alias": null,
            "args": null,
            "concreteType": "HouseholdFollowUp",
            "kind": "LinkedField",
            "name": "followUp",
            "plural": false,
            "selections": [
              (v6/*: any*/),
              {
                "alias": null,
                "args": null,
                "kind": "ScalarField",
                "name": "flaggedAt",
                "storageKey": null
              }
            ],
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
      (v0/*: any*/),
      (v1/*: any*/)
    ],
    "kind": "Fragment",
    "metadata": null,
    "name": "HouseholdReviewPageConfirmMutation",
    "selections": (v7/*: any*/),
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
    "name": "HouseholdReviewPageConfirmMutation",
    "selections": (v7/*: any*/)
  },
  "params": {
    "cacheID": "653959cf561cdf8f4000471f969852ed",
    "id": null,
    "metadata": {},
    "name": "HouseholdReviewPageConfirmMutation",
    "operationKind": "mutation",
    "text": "mutation HouseholdReviewPageConfirmMutation(\n  $instanceId: ID!\n  $confirmations: [HouseholdEnrichmentConfirmation!]!\n) {\n  confirmHouseholdEnrichment(instanceId: $instanceId, confirmations: $confirmations) {\n    transaction {\n      id\n      accountId\n      postedDate\n      amountCents\n      currency\n      description\n      balanceAfterCents\n      bankTxnType\n      bankCategory\n      bankMerchant\n      kind\n      category\n      merchantId\n      tags\n      beneficiaryPersonId\n      essential\n      business\n      eventId\n      spread {\n        from\n        to\n      }\n      audCents\n      transferTxnId\n      refundOfTxnId\n      refundedByTxnIds\n      splits {\n        amountCents\n        note\n        category\n        business\n      }\n      financeLink {\n        kind\n        recordId\n      }\n      provenance {\n        field\n        source\n        confidence\n        confirmed\n      }\n      followUp {\n        note\n        flaggedAt\n      }\n    }\n  }\n}\n"
  }
};
})();

(node as any).hash = "df5c7136caa198eaee51812255930e9e";

export default node;
