import type { BasisLanguage } from './tokens.js';

/** The words that the examiner reads in the basis table. */
export interface BasisWords {
  title: string;
  claims: string;
  application: string;
  claim: string;
  amendment: string;
  basis: string;
  basisToAdd: string;
  /** In place of the basis when the full claim is deleted. */
  claimDeleted: string;
  deleted: string;
  /** The number of a claim that is deleted in full. The amended claims can have the same number again. */
  deletedClaim: (claim: number) => string;
  replaces: string;
  quote: (text: string) => string;
  more: (count: number) => string;
  page: string;
  line: string;
  sheetOfPdf: (sheet: number | undefined) => string;
  paragraphOfWord: (paragraph: number) => string;
}

const EN: BasisWords = {
  title: 'Basis of the amendments',
  claims: 'Claims:',
  application: 'Application as filed:',
  claim: 'Claim',
  amendment: 'Amendment',
  basis: 'Basis in the application as filed',
  basisToAdd: 'Basis to be added',
  claimDeleted: 'Claim deleted',
  deleted: 'Deleted:',
  deletedClaim: (claim) => `${claim} (deleted)`,
  replaces: 'Replaces:',
  quote: (text) => `“${text}”`,
  more: (count) => `and ${count} more`,
  page: 'page',
  line: 'line',
  sheetOfPdf: (sheet) => `sheet ${sheet} of the PDF`,
  paragraphOfWord: (paragraph) => `paragraph ${paragraph} of the Word file`,
};

const DE: BasisWords = {
  title: 'Grundlage der Änderungen',
  claims: 'Ansprüche:',
  application: 'Ursprünglich eingereichte Anmeldung:',
  claim: 'Anspruch',
  amendment: 'Änderung',
  basis: 'Grundlage in der ursprünglich eingereichten Anmeldung',
  basisToAdd: 'Grundlage zu ergänzen',
  claimDeleted: 'Anspruch gestrichen',
  deleted: 'Gestrichen:',
  deletedClaim: (claim) => `${claim} (gestrichen)`,
  replaces: 'Ersetzt:',
  quote: (text) => `„${text}“`,
  more: (count) => (count === 1 ? 'und 1 weitere Stelle' : `und ${count} weitere Stellen`),
  page: 'Seite',
  line: 'Zeile',
  sheetOfPdf: (sheet) => `Blatt ${sheet} der PDF-Datei`,
  paragraphOfWord: (paragraph) => `Absatz ${paragraph} der Word-Datei`,
};

const FR: BasisWords = {
  title: 'Fondement des modifications',
  claims: 'Revendications\u00a0:',
  application: 'Demande telle que déposée\u00a0:',
  claim: 'Revendication',
  amendment: 'Modification',
  basis: 'Fondement dans la demande telle que déposée',
  basisToAdd: 'Fondement à compléter',
  claimDeleted: 'Revendication supprimée',
  deleted: 'Supprimé\u00a0:',
  deletedClaim: (claim) => `${claim} (supprimée)`,
  replaces: 'Remplace\u00a0:',
  quote: (text) => `«\u00a0${text}\u00a0»`,
  more: (count) => (count === 1 ? 'et 1 autre passage' : `et ${count} autres passages`),
  page: 'page',
  line: 'ligne',
  sheetOfPdf: (sheet) => `feuille ${sheet} du PDF`,
  paragraphOfWord: (paragraph) => `paragraphe ${paragraph} du fichier Word`,
};

export function basisWords(language: BasisLanguage): BasisWords {
  if (language === 'de') return DE;
  return language === 'fr' ? FR : EN;
}
