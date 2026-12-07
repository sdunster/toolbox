/**
 * @generated SignedSource<<d8a0bfc7e38ecd65360f2472683645a1>>
 * @lightSyntaxTransform
 * @nogrep
 */

/* tslint:disable */
/* eslint-disable */
// @ts-nocheck

import { ConcreteRequest } from 'relay-runtime';
export type HouseholdEnrichmentField = "BENEFICIARY" | "BUSINESS" | "CATEGORY" | "ESSENTIAL" | "EVENT" | "FINANCE" | "KIND" | "MERCHANT" | "REFUND" | "SPLITS" | "TAGS" | "TRANSFER" | "%future added value";
export type HouseholdEnrichmentSource = "HUMAN" | "LLM" | "RULE" | "%future added value";
export type HouseholdFinanceLinkKind = "EXPENSE" | "INVOICE_PAYMENT" | "%future added value";
export type HouseholdTxnKind = "FEE" | "INCOME" | "INTEREST" | "INVESTMENT" | "NOTICE" | "REFUND" | "SPEND" | "TAX" | "TRANSFER" | "%future added value";
export type HouseholdReviewPageQuery$variables = {
  instanceId: string;
};
export type HouseholdReviewPageQuery$data = {
  readonly householdAccounts: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdCategories: ReadonlyArray<{
    readonly id: string;
    readonly label: string;
  }>;
  readonly householdEvents: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdFollowUps: ReadonlyArray<{
    readonly accountId: string;
    readonly amountCents: number;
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
    readonly tags: ReadonlyArray<string>;
    readonly transferTxnId: string | null | undefined;
  }>;
  readonly householdMerchants: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdPeople: ReadonlyArray<{
    readonly id: string;
    readonly name: string;
  }>;
  readonly householdUnconfirmedTransactions: ReadonlyArray<{
    readonly accountId: string;
    readonly amountCents: number;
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
    readonly tags: ReadonlyArray<string>;
    readonly transferTxnId: string | null | undefined;
  }>;
};
export type HouseholdReviewPageQuery = {
  response: HouseholdReviewPageQuery$data;
  variables: HouseholdReviewPageQuery$variables;
};

const node: ConcreteRequest = (function(){
var v0 = [
  {
    "defaultValue": null,
    "kind": "LocalArgument",
    "name": "instanceId"
  }
],
v1 = {
  "kind": "Variable",
  "name": "instanceId",
  "variableName": "instanceId"
},
v2 = [
  (v1/*: any*/)
],
v3 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "id",
  "storageKey": null
},
v4 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "amountCents",
  "storageKey": null
},
v5 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "kind",
  "storageKey": null
},
v6 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "category",
  "storageKey": null
},
v7 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "business",
  "storageKey": null
},
v8 = {
  "alias": null,
  "args": null,
  "kind": "ScalarField",
  "name": "note",
  "storageKey": null
},
v9 = [
  (v3/*: any*/),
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
  (v4/*: any*/),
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
  (v5/*: any*/),
  (v6/*: any*/),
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
  (v7/*: any*/),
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
      (v4/*: any*/),
      (v8/*: any*/),
      (v6/*: any*/),
      (v7/*: any*/)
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
      (v5/*: any*/),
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
      (v8/*: any*/),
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
v10 = [
  (v3/*: any*/),
  {
    "alias": null,
    "args": null,
    "kind": "ScalarField",
    "name": "name",
    "storageKey": null
  }
],
v11 = [
  {
    "kind": "Literal",
    "name": "includeArchived",
    "value": true
  },
  (v1/*: any*/)
],
v12 = [
  {
    "alias": null,
    "args": (v2/*: any*/),
    "concreteType": "HouseholdTransaction",
    "kind": "LinkedField",
    "name": "householdUnconfirmedTransactions",
    "plural": true,
    "selections": (v9/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": (v2/*: any*/),
    "concreteType": "HouseholdTransaction",
    "kind": "LinkedField",
    "name": "householdFollowUps",
    "plural": true,
    "selections": (v9/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": [
      {
        "kind": "Literal",
        "name": "includeClosed",
        "value": true
      },
      (v1/*: any*/)
    ],
    "concreteType": "HouseholdAccount",
    "kind": "LinkedField",
    "name": "householdAccounts",
    "plural": true,
    "selections": (v10/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": (v11/*: any*/),
    "concreteType": "HouseholdPerson",
    "kind": "LinkedField",
    "name": "householdPeople",
    "plural": true,
    "selections": (v10/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": (v2/*: any*/),
    "concreteType": "HouseholdMerchant",
    "kind": "LinkedField",
    "name": "householdMerchants",
    "plural": true,
    "selections": (v10/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": (v11/*: any*/),
    "concreteType": "HouseholdEvent",
    "kind": "LinkedField",
    "name": "householdEvents",
    "plural": true,
    "selections": (v10/*: any*/),
    "storageKey": null
  },
  {
    "alias": null,
    "args": null,
    "concreteType": "HouseholdCategory",
    "kind": "LinkedField",
    "name": "householdCategories",
    "plural": true,
    "selections": [
      (v3/*: any*/),
      {
        "alias": null,
        "args": null,
        "kind": "ScalarField",
        "name": "label",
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
    "metadata": {
      "throwOnFieldError": true
    },
    "name": "HouseholdReviewPageQuery",
    "selections": (v12/*: any*/),
    "type": "QueryRoot",
    "abstractKey": null
  },
  "kind": "Request",
  "operation": {
    "argumentDefinitions": (v0/*: any*/),
    "kind": "Operation",
    "name": "HouseholdReviewPageQuery",
    "selections": (v12/*: any*/)
  },
  "params": {
    "cacheID": "1f9f318c014e1cd24bae507898a66c03",
    "id": null,
    "metadata": {},
    "name": "HouseholdReviewPageQuery",
    "operationKind": "query",
    "text": "query HouseholdReviewPageQuery(\n  $instanceId: ID!\n) {\n  householdUnconfirmedTransactions(instanceId: $instanceId) {\n    id\n    accountId\n    postedDate\n    amountCents\n    currency\n    description\n    balanceAfterCents\n    bankTxnType\n    bankCategory\n    bankMerchant\n    kind\n    category\n    merchantId\n    tags\n    beneficiaryPersonId\n    essential\n    business\n    eventId\n    transferTxnId\n    refundOfTxnId\n    refundedByTxnIds\n    splits {\n      amountCents\n      note\n      category\n      business\n    }\n    financeLink {\n      kind\n      recordId\n    }\n    provenance {\n      field\n      source\n      confidence\n      confirmed\n    }\n    followUp {\n      note\n      flaggedAt\n    }\n  }\n  householdFollowUps(instanceId: $instanceId) {\n    id\n    accountId\n    postedDate\n    amountCents\n    currency\n    description\n    balanceAfterCents\n    bankTxnType\n    bankCategory\n    bankMerchant\n    kind\n    category\n    merchantId\n    tags\n    beneficiaryPersonId\n    essential\n    business\n    eventId\n    transferTxnId\n    refundOfTxnId\n    refundedByTxnIds\n    splits {\n      amountCents\n      note\n      category\n      business\n    }\n    financeLink {\n      kind\n      recordId\n    }\n    provenance {\n      field\n      source\n      confidence\n      confirmed\n    }\n    followUp {\n      note\n      flaggedAt\n    }\n  }\n  householdAccounts(instanceId: $instanceId, includeClosed: true) {\n    id\n    name\n  }\n  householdPeople(instanceId: $instanceId, includeArchived: true) {\n    id\n    name\n  }\n  householdMerchants(instanceId: $instanceId) {\n    id\n    name\n  }\n  householdEvents(instanceId: $instanceId, includeArchived: true) {\n    id\n    name\n  }\n  householdCategories {\n    id\n    label\n  }\n}\n"
  }
};
})();

(node as any).hash = "5f2b649ed9d0a83fb1d7a19c5b291ff3";

export default node;
