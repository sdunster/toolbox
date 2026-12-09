/**
 * @generated SignedSource<<67c36fbd1121bad328bcef669076ab4f>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ReaderFragment } from 'relay-runtime';
export type HouseholdEnrichmentField = "AUD_AMOUNT" | "BENEFICIARY" | "BUSINESS" | "CATEGORY" | "ESSENTIAL" | "EVENT" | "FINANCE" | "KIND" | "MERCHANT" | "REFUND" | "SPLITS" | "SPREAD" | "TAGS" | "TRANSFER" | "%future added value";
export type HouseholdEnrichmentSource = "HUMAN" | "LLM" | "RULE" | "%future added value";
export type HouseholdFinanceLinkKind = "EXPENSE" | "INVOICE_PAYMENT" | "%future added value";
export type HouseholdTxnKind = "FEE" | "INCOME" | "INTEREST" | "INVESTMENT" | "NOTICE" | "REFUND" | "SPEND" | "TAX" | "TRANSFER" | "%future added value";
import { FragmentRefs } from "relay-runtime";
export type HouseholdReviewTxn_txn$data = {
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
  readonly " $fragmentType": "HouseholdReviewTxn_txn";
};
export type HouseholdReviewTxn_txn$key = {
  readonly " $data"?: HouseholdReviewTxn_txn$data;
  readonly " $fragmentSpreads": FragmentRefs<"HouseholdReviewTxn_txn">;
};

const node: ReaderFragment = (function(){
var v0 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "amountCents",
  "storageKey": null
},
v1 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "kind",
  "storageKey": null
},
v2 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "category",
  "storageKey": null
},
v3 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "business",
  "storageKey": null
},
v4 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "note",
  "storageKey": null
};
return {
  "argumentDefinitions": [],
  "kind": "Fragment",
  "metadata": null,
  "name": "HouseholdReviewTxn_txn",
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
    (v0/*: any*/),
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
    (v1/*: any*/),
    (v2/*: any*/),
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
    (v3/*: any*/),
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
        (v0/*: any*/),
        (v4/*: any*/),
        (v2/*: any*/),
        (v3/*: any*/)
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
        (v1/*: any*/),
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
        (v4/*: any*/),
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
  "type": "HouseholdTransaction",
  "abstractKey": null
};
})();

(node as any).hash = "fc681b3a9d12ce0adeb3bb61b6acfc8b";

export default node;
