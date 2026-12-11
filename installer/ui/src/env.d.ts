/// <reference types="vite/client" />

declare module 'virtual:legal-docs' {
  export interface LegalInlineRun {
    type: 'text' | 'bold' | 'code';
    text: string;
  }

  export interface LegalListItem {
    runs: LegalInlineRun[];
    subItems: LegalInlineRun[][];
  }

  export type LegalBlock =
    | { type: 'heading'; level: 2 | 3; runs: LegalInlineRun[] }
    | { type: 'paragraph'; runs: LegalInlineRun[] }
    | { type: 'ordered-list' | 'unordered-list'; items: LegalListItem[] }
    | { type: 'table'; headers: LegalInlineRun[][]; rows: LegalInlineRun[][][] };

  export interface LegalDocument {
    title: string;
    meta: LegalInlineRun[][];
    blocks: LegalBlock[];
  }

  export interface EmbeddedLegalDocs {
    terms: LegalDocument;
    privacy: LegalDocument;
    licenses: {
      mit: string;
      apache: string;
    };
  }

  const legalDocs: EmbeddedLegalDocs;
  export default legalDocs;
}
