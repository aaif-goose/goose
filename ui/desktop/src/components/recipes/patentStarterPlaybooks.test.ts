import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
  DEFENCE_PACKAGES_TOOL,
  FILING_PLANS_TOOL,
  GRANT_PACKAGES_TOOL,
  RESPONSE_PACKAGES_TOOL,
} from '@patbeam/craft';
import {
  PATENT_PLAYBOOK_CATEGORIES,
  PATENT_STARTER_PLAYBOOKS,
  type PatentPlaybookCategory,
} from './patentStarterPlaybooks';
import { recipeFormSchema } from './shared/recipeFormSchema';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const BUILTIN_SKILLS_DIR = path.resolve(
  HERE,
  '../../../../../crates/goose/src/skills/builtins'
);

const TEMPLATE_VAR_REGEX = /\{\{\s*([a-zA-Z_][a-zA-Z0-9_]*)\s*\}\}/g;
const LOAD_SKILL_REGEX = /load_skill\(\s*["']([^"']+)["']\s*\)/g;
const KEBAB_CASE_REGEX = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;

const LEGACY_DEAD_TOKENS = [
  'write_patent_results',
  'mcp__flowleap__',
  'flowleap://',
  'patbeam-patent-data',
  'compare_claims',
] as const;

function extractTemplateVariables(text: string): Set<string> {
  const vars = new Set<string>();
  for (const match of text.matchAll(TEMPLATE_VAR_REGEX)) {
    vars.add(match[1]);
  }
  return vars;
}

function extractLoadSkillTargets(text: string): string[] {
  return Array.from(text.matchAll(LOAD_SKILL_REGEX), (match) => match[1]);
}

function readSkillFrontmatterName(skillFilePath: string): string | null {
  const content = fs.readFileSync(skillFilePath, 'utf8');
  const frontmatterMatch = content.match(/^---\r?\n([\s\S]*?)\r?\n---/);
  if (!frontmatterMatch) {
    return null;
  }
  const nameMatch = frontmatterMatch[1].match(/^name:\s*["']?([^"'\r\n]+)["']?\s*$/m);
  return nameMatch ? nameMatch[1].trim() : null;
}

describe('PATENT_STARTER_PLAYBOOKS catalog integrity', () => {
  it('defines 8 frozen starter playbooks with valid categories, unique IDs, and unique titles', () => {
    expect(Object.isFrozen(PATENT_STARTER_PLAYBOOKS)).toBe(true);
    expect(Object.isFrozen(PATENT_PLAYBOOK_CATEGORIES)).toBe(true);
    expect(PATENT_STARTER_PLAYBOOKS).toHaveLength(8);

    const validCategories = new Set<PatentPlaybookCategory>(['prosecution', 'drafting', 'search-risk']);
    const categoryTabIds = PATENT_PLAYBOOK_CATEGORIES.map((tab) => tab.id);
    expect(categoryTabIds[0]).toBe('all');
    for (const category of validCategories) {
      expect(categoryTabIds).toContain(category);
    }

    const seenIds = new Set<string>();
    const seenTitles = new Set<string>();

    for (const playbook of PATENT_STARTER_PLAYBOOKS) {
      expect(playbook.id).toMatch(KEBAB_CASE_REGEX);
      expect(seenIds.has(playbook.id)).toBe(false);
      seenIds.add(playbook.id);

      expect(validCategories.has(playbook.category)).toBe(true);
      expect(playbook.badge.trim().length).toBeGreaterThan(0);
      expect(playbook.skills.length).toBeGreaterThan(0);
      expect(playbook.deliverables.length).toBeGreaterThan(0);

      expect(seenTitles.has(playbook.recipe.title)).toBe(false);
      seenTitles.add(playbook.recipe.title);
    }
  });

  it('produces valid Goose Recipe objects passing form schema and backend parameter invariants', () => {
    for (const playbook of PATENT_STARTER_PLAYBOOKS) {
      const { recipe } = playbook;

      expect(recipe.version).toBe('1.0.0');
      expect(recipe.title.trim().length).toBeGreaterThanOrEqual(3);
      expect(recipe.description.trim().length).toBeGreaterThanOrEqual(10);
      expect(recipe.instructions?.trim().length ?? 0).toBeGreaterThanOrEqual(20);
      expect(recipe.prompt?.trim().length ?? 0).toBeGreaterThan(0);

      // Must omit extensions (never set extensions: [] which disables user defaults).
      expect(recipe.extensions).toBeUndefined();

      // Activities must be non-empty, crisp starter chips.
      expect(recipe.activities).toBeDefined();
      expect(recipe.activities!.length).toBe(3);
      for (const activity of recipe.activities!) {
        expect(activity.trim().length).toBeGreaterThan(0);
      }

      // Passes the UI recipe editor form schema so "Customize" works cleanly.
      const parsed = recipeFormSchema.safeParse({
        title: recipe.title,
        description: recipe.description,
        instructions: recipe.instructions ?? '',
        prompt: recipe.prompt ?? undefined,
        activities: recipe.activities ?? [],
        parameters: recipe.parameters ?? [],
      });
      expect(parsed.success, `recipeFormSchema failed for ${playbook.id}`).toBe(true);

      // Validate backend Rust validate_recipe.rs parameter invariants.
      const parameters = recipe.parameters ?? [];
      expect(parameters.length).toBeGreaterThan(0);

      const declaredKeys = new Set<string>();
      for (const param of parameters) {
        expect(declaredKeys.has(param.key), `duplicate parameter ${param.key} in ${playbook.id}`).toBe(
          false
        );
        declaredKeys.add(param.key);

        if (param.requirement === 'optional') {
          expect(
            typeof param.default === 'string' && param.default.trim().length > 0,
            `optional parameter ${param.key} in ${playbook.id} must have a non-empty default`
          ).toBe(true);
        }

        if (param.input_type === 'file') {
          expect(
            param.default,
            `file parameter ${param.key} in ${playbook.id} cannot have a default`
          ).toBeUndefined();
        }

        if (param.input_type === 'select') {
          expect(Array.isArray(param.options) && param.options.length > 0).toBe(true);
          if (param.default != null) {
            expect(param.options).toContain(param.default);
          }
        }
      }

      // Bidirectional match between {{ param }} references and declared parameters.
      const templateText = `${recipe.instructions ?? ''}\n${recipe.prompt ?? ''}`;
      const referencedKeys = extractTemplateVariables(templateText);

      for (const referenced of referencedKeys) {
        expect(
          declaredKeys.has(referenced),
          `undeclared template variable {{ ${referenced} }} in ${playbook.id}`
        ).toBe(true);
      }
      for (const declared of declaredKeys) {
        expect(
          referencedKeys.has(declared),
          `unreferenced parameter "${declared}" in ${playbook.id}`
        ).toBe(true);
      }
    }
  });

  it('cross-checks every playbook skill and load_skill() reference against compiled built-in skills on disk', () => {
    expect(fs.existsSync(BUILTIN_SKILLS_DIR)).toBe(true);

    const diskSkillNames = new Set<string>();
    for (const entry of fs.readdirSync(BUILTIN_SKILLS_DIR, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const skillMdPath = path.join(BUILTIN_SKILLS_DIR, entry.name, 'SKILL.md');
      if (!fs.existsSync(skillMdPath)) continue;
      const frontmatterName = readSkillFrontmatterName(skillMdPath);
      expect(frontmatterName, `missing frontmatter name in ${skillMdPath}`).toBe(entry.name);
      diskSkillNames.add(entry.name);
    }

    expect(diskSkillNames.size).toBeGreaterThanOrEqual(10);

    for (const playbook of PATENT_STARTER_PLAYBOOKS) {
      const text = `${playbook.recipe.instructions ?? ''}\n${playbook.recipe.prompt ?? ''}`;
      const loadedSkills = extractLoadSkillTargets(text);

      expect(loadedSkills.length, `no load_skill() calls in ${playbook.id}`).toBeGreaterThan(0);

      for (const skill of playbook.skills) {
        expect(
          diskSkillNames.has(skill),
          `playbook "${playbook.id}" declares unknown built-in skill "${skill}"`
        ).toBe(true);
        expect(
          loadedSkills,
          `playbook "${playbook.id}" declares skill "${skill}" without invoking load_skill("${skill}")`
        ).toContain(skill);
      }

      for (const loaded of loadedSkills) {
        const baseSkill = loaded.split('/')[0];
        expect(
          diskSkillNames.has(baseSkill),
          `playbook "${playbook.id}" loads unknown built-in skill "${loaded}"`
        ).toBe(true);
      }
    }
  });

  it('contains zero legacy dead tokens across all playbook definitions', () => {
    const serialized = JSON.stringify(PATENT_STARTER_PLAYBOOKS);
    for (const deadToken of LEGACY_DEAD_TOKENS) {
      expect(serialized, `found legacy dead token "${deadToken}"`).not.toContain(deadToken);
    }
  });

  it('preserves mandatory legal guardrails and staged .docx safety rules', () => {
    const byId = new Map(PATENT_STARTER_PLAYBOOKS.map((playbook) => [playbook.id, playbook]));

    // FTO playbook must preserve loud non-opinion and §284 willfulness/privilege framing.
    const fto = byId.get('fto-first-pass-screen');
    expect(fto).toBeDefined();
    const ftoText = `${fto!.recipe.instructions}\n${fto!.recipe.prompt}`;
    expect(ftoText).toContain('NOT A FREEDOM-TO-OPERATE OPINION');
    expect(ftoText).toMatch(/§\s*284/);
    expect(ftoText.toLowerCase()).toContain('willfulness');
    expect(ftoText.toLowerCase()).toContain('privilege');

    // Office Action and Basis/Spec QA playbooks must enforce staged .docx tracked changes without overwriting.
    for (const id of ['office-action-response-playbook', 'basis-and-spec-qa-audit']) {
      const playbook = byId.get(id);
      expect(playbook).toBeDefined();
      const text = `${playbook!.recipe.instructions}\n${playbook!.recipe.prompt}`;
      expect(text).toContain('propose_docx_changes');
      expect(text.toLowerCase()).toContain('never overwrite');
      expect(text).toContain('find_passage');
      expect(text).toContain('patbeam://open');
    }

    // The attorney chooses the strategy before the office action playbook drafts anything.
    const officeAction = byId.get('office-action-response-playbook')!.recipe;
    expect(officeAction.instructions).toContain(RESPONSE_PACKAGES_TOOL);
    expect(officeAction.prompt).toContain('Draft nothing before I choose');

    // The attorney chooses the filing plan before the disclosure playbook drafts anything.
    const disclosure = byId.get('idf-triage-first-claims')!.recipe;
    expect(disclosure.instructions).toContain(FILING_PLANS_TOOL);
    expect(disclosure.prompt).toContain('Draft nothing before I choose');

    const grant = byId.get('grant-and-divisional')!.recipe;
    expect(grant.instructions).toContain(GRANT_PACKAGES_TOOL);
    expect(grant.instructions).toContain('Approve, pay and file nothing');
    expect(grant.prompt).toContain('Draft nothing before I choose');

    const defence = byId.get('opposition-defence')!.recipe;
    expect(defence.instructions).toContain(DEFENCE_PACKAGES_TOOL);
    expect(defence.instructions).toContain('File nothing');
    expect(defence.prompt).toContain('Draft nothing before I choose');

    // IDF triage playbook must prioritize bar-date / public-disclosure emergency checks.
    const idf = byId.get('idf-triage-first-claims');
    expect(idf).toBeDefined();
    expect(idf!.recipe.activities![0].toLowerCase()).toContain('bar date');
    expect(`${idf!.recipe.instructions}\n${idf!.recipe.prompt}`.toLowerCase()).toContain(
      'public-disclosure'
    );
  });
});
