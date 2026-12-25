import type { Recipe } from '../../recipe';

export type PatentPlaybookCategory = 'prosecution' | 'drafting' | 'search-risk';

export interface PatentStarterPlaybook {
  id: string;
  category: PatentPlaybookCategory;
  badge: string;
  skills: readonly string[];
  deliverables: readonly string[];
  recipe: Recipe;
}

export const PATENT_PLAYBOOK_CATEGORIES: ReadonlyArray<{
  id: PatentPlaybookCategory | 'all';
  label: string;
}> = Object.freeze([
  { id: 'all', label: 'All' },
  { id: 'prosecution', label: 'Prosecution & Opposition' },
  { id: 'drafting', label: 'Drafting & QA' },
  { id: 'search-risk', label: 'Search & Risk' },
]);

export const PATENT_STARTER_PLAYBOOKS: readonly PatentStarterPlaybook[] = Object.freeze([
  {
    id: 'office-action-response-playbook',
    category: 'prosecution',
    badge: 'EPO · USPTO · DE',
    skills: ['office-action-response', 'amendment-basis-audit'],
    deliverables: [
      '2–4 response packages to choose from',
      'Reply letter & staged .docx tracked changes',
      'Basis table',
      'Optional client letter',
    ],
    recipe: {
      version: '1.0.0',
      title: 'Office Action Response',
      description:
        'Check each objection against the cited art, choose between complete response packages with alternatives and basis, then get the reply letter and tracked changes for the package you chose.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("office-action-response")` and `load_skill("amendment-basis-audit")` before starting substantive work, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Read the office action, pending claims, as-filed text, and cited references in the matter folder (`read_pdf` / `read_docx`). Verify every quoted local PDF passage with `find_passage` and attach clickable `patbeam://open` links.',
        'Before you draft anything, show the attorney 2 to 4 complete response packages with `offer_response_packages`. Each package answers every objection, and gives the alternatives that the attorney can choose from (feature, claim wording, line of argument, order of auxiliary requests) with verbatim as-filed basis and risks. Recommend one, then stop and wait for the choice.',
        'After the attorney chooses, draft exactly that package with the chosen options and extras. Audit every claim amendment verbatim against the original application as filed, flagging borderline shifts with `[review]`.',
        'For any existing `.docx` claims or response template, stage native Word tracked changes strictly via `propose_docx_changes` — never overwrite an existing `.docx`. Use `write_docx` only for a brand-new response document.',
        'After the draft, offer a matter-scoped interactive Rejection & Feature Matrix View via `create_app` for multi-reference rejections, and offer an optional `darkline` PDF preflight check when preparing filing PDFs if `darkline` is connected.',
      ].join('\n\n'),
      prompt:
        'Prepare the response to {{ office_action_file }} using jurisdiction setting "{{ jurisdiction }}". What matters most in this case: {{ priority }}. Start with the response period, the objections, and what the cited passages really say. Then show me complete response packages to choose from. Draft nothing before I choose.',
      activities: [
        'Check the objections against the cited art',
        'Show me response packages to choose from',
        'Explain the options in a letter to the client',
      ],
      parameters: [
        {
          key: 'office_action_file',
          input_type: 'string',
          requirement: 'optional',
          default: 'the latest office action PDF in this matter',
          description: 'Office action PDF filename or description in the active matter folder',
        },
        {
          key: 'jurisdiction',
          input_type: 'select',
          requirement: 'optional',
          default: 'Auto-detect from matter',
          options: ['Auto-detect from matter', 'EPO', 'USPTO', 'DPMA (DE)'],
          description: 'Patent office framework to apply (or auto-detect from the office action)',
        },
        {
          key: 'priority',
          input_type: 'select',
          requirement: 'optional',
          default: 'Not decided, recommend a balance',
          options: [
            'Not decided, recommend a balance',
            'Broad protection',
            'Fast grant',
            'Low cost',
            'Cover a specific product (I will name it)',
          ],
          description: 'What matters most in this case. The recommendation follows it.',
        },
      ],
    },
  },
  {
    id: 'prior-art-feature-matrix',
    category: 'search-risk',
    badge: 'EPO OPS · USPTO · NPL',
    skills: ['prior-art-search', 'claim-chart'],
    deliverables: ['Reproducible query log', 'Element-by-element matrix', 'Interactive feature View'],
    recipe: {
      version: '1.0.0',
      title: 'Prior-Art Search & Feature Matrix',
      description:
        'Run a reproducible multi-office patent and NPL prior-art search, confirm the [1p][1a][1b] claim parse, and map the closest references into an evidence-linked feature matrix.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("prior-art-search")` and `load_skill("claim-chart")` before searching or charting, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Confirm the `[1p][1a][1b]` feature parse and critical date cutoff first, then run reproducible multi-track queries across live patent offices and non-patent literature while preserving publication kind codes.',
        'Separate single-reference novelty from multi-reference inventive-step / obviousness combinations, verify every local PDF quote with `find_passage` (`patbeam://open`), and flag structural cognates as construction-dependent `[review]`.',
        'Offer a filterable matter-scoped Feature Matrix View via `create_app` with clickable `patbeam://open` links; use `write_docx` for a brand-new Word matrix or `propose_docx_changes` if updating an existing `.docx` (never overwrite).',
      ].join('\n\n'),
      prompt:
        'Conduct a prior-art search and feature matrix for {{ invention_summary }} with critical date cutoff "{{ critical_date }}". Confirm the `[1p][1a][1b]` feature breakdown, log reproducible queries, and map the closest references element by element.',
      activities: [
        'Run multi-office patent & NPL search',
        'Map top references to [1p][1a][1b] elements',
        'Build filterable feature-matrix View',
      ],
      parameters: [
        {
          key: 'invention_summary',
          input_type: 'string',
          requirement: 'optional',
          default: 'the active invention disclosure or claims in this matter',
          description: 'Claims, disclosure filename, or technical summary to search',
        },
        {
          key: 'critical_date',
          input_type: 'string',
          requirement: 'optional',
          default: 'Auto-detect earliest priority or filing date from this matter',
          description: 'Priority, filing, or effective critical date cutoff for prior art',
        },
      ],
    },
  },
  {
    id: 'idf-triage-first-claims',
    category: 'drafting',
    badge: 'EP · US · PCT',
    skills: ['idf-triage', 'claim-drafting'],
    deliverables: ['Bar-date & 6-screen triage memo', 'Layered draft claim set', 'Optional .docx export'],
    recipe: {
      version: '1.0.0',
      title: 'IDF Triage & First Draft Claims',
      description:
        'Screen a new invention disclosure for urgent bar-date risks and patentability across six intake screens, surface inventor gaps, and draft a layered multi-office claim set.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("idf-triage")` and `load_skill("claim-drafting")` before triaging or drafting, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Lead with an urgent public-disclosure and statutory bar-date check (EP absolute novelty vs. US 1-year grace period). Treat the IDF as strictly confidential unfiled matter and generalize proprietary terms before any external query.',
        'Read the full disclosure (`read_pdf` / `read_docx`), verify quoted passages via `find_passage` with `patbeam://open` links, capture technical gap questions for the inventors, and draft layered independent and dependent claims tailored to the target offices.',
        'Deliver the triage memo and claim set in chat; export a brand-new `.docx` claim set via `write_docx` when requested, or stage revisions to an existing `.docx` strictly via `propose_docx_changes` (never overwrite).',
      ].join('\n\n'),
      prompt:
        'Triage {{ disclosure_file }} for target filing offices "{{ target_offices }}". Start with an immediate bar-date and public-disclosure risk check, complete the six-screen intake triage and inventor gap list, and prepare a first layered draft claim set.',
      activities: [
        'Check bar dates & public-disclosure risk',
        'Run 6-screen IDF triage & inventor gap list',
        'Draft layered independent & dependent claims',
      ],
      parameters: [
        {
          key: 'disclosure_file',
          input_type: 'string',
          requirement: 'optional',
          default: 'the invention disclosure in this matter',
          description: 'Invention disclosure PDF/.docx filename or summary in the active matter',
        },
        {
          key: 'target_offices',
          input_type: 'string',
          requirement: 'optional',
          default: 'EP, US, PCT',
          description: 'Target filing offices or dual-filing strategy (e.g., EP, US, PCT, DE)',
        },
      ],
    },
  },
  {
    id: 'basis-and-spec-qa-audit',
    category: 'drafting',
    badge: 'Art. 123(2) · §112',
    skills: ['amendment-basis-audit', 'spec-quality-check'],
    deliverables: ['Verbatim basis audit table', 'Six-pass spec & claim QA log', 'Staged .docx tracked changes'],
    recipe: {
      version: '1.0.0',
      title: 'Art. 123(2) / §112 Basis & Spec QA',
      description:
        'Verify every claim amendment verbatim against the as-filed specification for Art. 123(2)/§112(a) compliance, run six-pass formal QA, and stage approved fixes as Word tracked changes.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("amendment-basis-audit")` and `load_skill("spec-quality-check")` before auditing, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Map every claim delta verbatim to the original as-filed application (and ancestor filings for divisionals/continuations) using `find_passage` and clickable `patbeam://open` links. Over-flag any borderline intermediate generalization or added-matter risk inline with `[review]`.',
        'Run the full specification and claim formal QA pass (antecedent basis, claim dependency integrity, reference numerals, Art. 84/§112(b) clarity, and patent profanity).',
        'Stage attorney-approved fixes into the working `.docx` strictly via `propose_docx_changes` — never overwrite an existing `.docx`. Offer an optional `darkline` PDF preflight check on filing-pair PDFs if `darkline` is connected.',
      ].join('\n\n'),
      prompt:
        'Audit {{ draft_file }} against {{ as_filed_file }} for Art. 123(2) / Art. 76(1) / 35 U.S.C. §112(a) amendment basis and full formal specification/claim QA. Cite verified `patbeam://open` passages for every basis check and prepare proposed fixes for staged `.docx` tracked changes.',
      activities: [
        'Audit Art. 123(2) / §112(a) amendment basis',
        'Run antecedent, numeral & clarity QA',
        'Stage approved fixes as .docx tracked changes',
      ],
      parameters: [
        {
          key: 'draft_file',
          input_type: 'string',
          requirement: 'optional',
          default: 'the working claims/specification .docx in this matter',
          description: 'Working draft claims or specification file to audit',
        },
        {
          key: 'as_filed_file',
          input_type: 'string',
          requirement: 'optional',
          default: 'the as-filed application PDF in this matter',
          description: 'Original as-filed application PDF (and ancestor filing if applicable)',
        },
      ],
    },
  },
  {
    id: 'fto-first-pass-screen',
    category: 'search-risk',
    badge: 'Privilege-Safe Screen',
    skills: ['fto-triage', 'claim-chart'],
    deliverables: ['Privilege-safe FTO risk register', 'EP/US legal-status & expiry log', 'Interactive FTO Risk View'],
    recipe: {
      version: '1.0.0',
      title: 'Freedom-to-Operate First-Pass Screen',
      description:
        'Run a recall-focused, privilege-safe FTO triage screen with mandatory non-opinion and §284 willfulness warnings, live EP/US status and expiry verification, and unread-claim gap tracking.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("fto-triage")` and `load_skill("claim-chart")` before starting, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Open every written output with the mandatory **NOT A FREEDOM-TO-OPERATE OPINION** banner and **35 U.S.C. §284 willfulness / attorney-client privilege** warning. Never issue unqualified "infringes" or "does not infringe" conclusions.',
        'Verify local product-specification passages via `find_passage` with clickable `patbeam://open` links, check live EP/US legal status, lapses, and expiry dates, and explicitly track unread claims or jurisdictions as coverage gaps.',
        'Offer a filterable matter-scoped FTO Risk Register View via `create_app` with clickable `patbeam://open` citations; export a new Word report via `write_docx` only if asked (never overwrite an existing `.docx`; use `propose_docx_changes` if revising one).',
      ].join('\n\n'),
      prompt:
        'Run a privilege-safe Freedom-to-Operate first-pass screen for {{ product_or_feature }} across target markets "{{ target_markets }}". Open with the mandatory non-opinion and §284 willfulness/privilege notice, verify live legal status and expiry, map key claims with unread-claim gap tracking, and flag high-priority references for counsel review.',
      activities: [
        'Run privilege-safe FTO patent screen',
        'Verify EP/US legal status, lapses & expiry',
        'Build FTO Risk Register View',
      ],
      parameters: [
        {
          key: 'product_or_feature',
          input_type: 'string',
          requirement: 'optional',
          default: 'the product specification in this matter',
          description: 'Product specification file or feature architecture to screen',
        },
        {
          key: 'target_markets',
          input_type: 'string',
          requirement: 'optional',
          default: 'EP, DE, US',
          description: 'Target commercialization jurisdictions (e.g., EP, DE, US)',
        },
      ],
    },
  },
  {
    id: 'invalidity-opposition-attack',
    category: 'prosecution',
    badge: 'Opposition · IPR · Nullity',
    skills: ['invalidity-analysis', 'claim-chart'],
    deliverables: ['Claim construction & attack memo', 'Dependent-claim Fallback Ladder', 'Interactive invalidity View'],
    recipe: {
      version: '1.0.0',
      title: 'Invalidity / Opposition Attack',
      description:
        'Decompose target patent claims, apply EPC G 1/24 or US claim construction, pull the examiner baseline, search targeted prior art, and stress-test independent and dependent Fallback Ladder claims.',
      author: {
        contact: 'PatBeam',
        metadata: 'Built-in starter patent playbook',
      },
      instructions: [
        'Load `load_skill("invalidity-analysis")` and `load_skill("claim-chart")` before starting, and follow the active `patent_doctrine.md` and `firm_style.md` guidance.',
        'Confirm the `[1p][1a][1b]` claim parse and forum-specific claim construction (EPC G 1/24 vs. US Phillips/BRI), retrieve the examiner baseline, and verify every local PDF quote with `find_passage` (`patbeam://open`) while preserving publication kind codes.',
        'Chart independent-claim attacks (Art. 54/56 or §§102/103 plus non-prior-art grounds such as Art. 123(2)/83/84 or §112) and build complete dependent-claim Fallback Ladder coverage without skipping dependent claims.',
        'Offer a matter-scoped interactive Invalidity Claim Chart & Fallback Ladder View via `create_app` with clickable `patbeam://open` links; use `write_docx` for a new memo or `propose_docx_changes` if revising an existing `.docx` (never overwrite).',
      ].join('\n\n'),
      prompt:
        'Build a forum-aware invalidity and opposition attack analysis against {{ target_patent }}. Confirm the `[1p][1a][1b]` claim decomposition and claim construction, pull the examiner baseline, map independent and dependent Fallback Ladder attacks, and prepare for an interactive invalidity chart View.',
      activities: [
        'Decompose claims & pull examiner baseline',
        'Map Art. 54/56 or §§102/103 + Fallback Ladder',
        'Build Invalidity Claim Chart View',
      ],
      parameters: [
        {
          key: 'target_patent',
          input_type: 'string',
          requirement: 'optional',
          default: 'the target patent PDF or publication number in this matter',
          description: 'Target patent PDF filename or publication number (with kind code if known)',
        },
      ],
    },
  },
]);
