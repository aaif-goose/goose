import { describe, expect, it } from 'vitest';
import { parseClaims, type ParsedClaim } from '../index.js';

/**
 * Realistic EN claim set modeled on public EP 23 755 468.8 (scale apparatus
 * with thermal displacement relief layers, flowleap-seed-firm/matters/EP23755468).
 */
const EN_SCALE_CLAIMS = `
CLAIMS

1. A scale apparatus comprising:
a substrate (10) according to a predetermined thermal expansion profile;
a first thermal displacement relief layer (12) disposed above the substrate;
an intermediate member (206) arranged on the first thermal displacement relief layer; and
a second thermal displacement relief layer (208) located below the intermediate member.

2. The scale apparatus according to claim 1, wherein the intermediate member (206) comprises a low-expansion alloy.

3. The scale apparatus of claim 1 or 2, wherein the substrate (10) is formed of steel.

4. The scale apparatus of any one of claims 1 to 3, further comprising an optical scale pattern formed on an upper surface of the intermediate member (206).

5. The scale apparatus as claimed in any preceding claim, wherein the first thermal displacement relief layer (12) is an elastomeric adhesive.

6. The scale apparatus according to the preceding claim, wherein the elastomeric adhesive has a thickness of 0.2 mm to 1.0 mm.

7. The scale apparatus as claimed in any one of claims 1, 2, 4 to 6, wherein the intermediate member (206) is mounted with a clearance gap.

8. A method of manufacturing a scale apparatus, the method comprising:
   1) providing a substrate (10);
   2) bonding a first thermal displacement relief layer (12) onto the substrate (10); and
   3) curing the assembly at a temperature of
20.5 °C for 30 minutes.

9. The method according to claim 8 for producing the scale apparatus of claim 1 or claim 2.

10. The scale apparatus as claimed in 8, wherein the adhesive is silicone-based.
`;

/**
 * Realistic DE claim set modeled on public EP 24 166 597.5 (Leiteranschlussklemme /
 * Kontaktbaugruppe, flowleap-seed-firm/matters/EP24166597).
 */
const DE_TERMINAL_CLAIMS = `
Patentansprüche

1. Kontaktbaugruppe (10) zum Anschließen eines elektrischen Leiters gemäß einer ersten Ausführungsform, die wenig Bauraum in Anspruch nimmt, umfassend:
a) ein Stromschienenbauteil (20), das als abgewinkeltes Profilbauteil ausgebildet ist,
b) ein Federbauteil (60) mit einer Klemmfeder (72) zum Festklemmen des Leiters an einer Klemmstelle (18),
c) eine Leitereinführöffnung (12) und einen Leitereinführkanal.

2. Kontaktbaugruppe nach Anspruch 1, dadurch gekennzeichnet, dass die Klemmstelle (18) an der ersten Wand (26) ausgebildet ist.

3. Kontaktbaugruppe nach Anspruch 1 oder 2, wobei eine Wand durch einen Abschnitt des Stromschienenbauteils (20) gebildet ist.

4. Kontaktbaugruppe nach einem der Ansprüche 1 bis 3, wobei die dritte Wand (22a, 62a) aufeinanderfolgende Abschnitte von Federbauteil (60) und Stromschienenbauteil (20) hat.

5. Kontaktbaugruppe gemäß dem vorhergehenden Anspruch, wobei das Federbauteil (60) einen U-förmig gebogenen Abschnitt (62a, 62b) aufweist.

6. Kontaktbaugruppe nach einem der vorhergehenden Ansprüche, wobei die Federzunge (72) eine abragende Betätigungslasche (74) aufweist.

7. Leiteranschlussklemme (110) mit einem Gehäuse (160) und wenigstens einer in dem Gehäuse angeordneten Kontaktbaugruppe (10) nach einem der Ansprüche 1 bis 4 oder 6.
`;

/**
 * Realistic FR EP claim set covering ASCII and typographic apostrophes, ranges,
 * disjunctive references, and preceding-claim references.
 */
const FR_SENSOR_CLAIMS = `
Revendications

1. Dispositif de codage de position selon l'invention, comprenant une règle optique (10) et une tête de lecture (20) configurée pour détecter un motif périodique.

2. Dispositif selon la revendication 1, caractérisé en ce que la règle optique (10) comporte une couche de découplage thermique (12).

3. Dispositif selon les revendications 1 ou 2, dans lequel la tête de lecture (20) comprend un réseau de photodétecteurs (24).

4. Dispositif selon l'une quelconque des revendications 1 à 3, dans lequel la règle optique (10) est montée sur un support métallique (16).

5. Dispositif selon l’une quelconque des revendications 1 à 4, comportant en outre un circuit de traitement de signal (30).

6. Dispositif selon la revendication précédente, dans lequel le circuit de traitement de signal (30) délivre un signal en quadrature.

7. Dispositif selon l'une quelconque des revendications précédentes, dans lequel la tête de lecture (20) est logée dans un boîtier étanche (40).
`;

function assertClaimTreeInvariants(claims: readonly ParsedClaim[]): void {
  const known = new Set(claims.map((c) => c.number));

  for (let i = 0; i < claims.length; i++) {
    const claim = claims[i];
    if (i > 0) {
      expect(claim.number).toBeGreaterThan(claims[i - 1].number);
    }

    if (claim.isIndependent) {
      expect(claim.parents).toEqual([]);
      expect(claim.dependencyStatus).toBe('parsed');
    }

    if (claim.dependencyStatus === 'unparsed') {
      expect(claim.isIndependent).toBe(false);
      expect(claim.parents).toEqual([]);
    }

    // Parents must be strictly sorted, unique, existing, and never self-referential
    for (let j = 0; j < claim.parents.length; j++) {
      const parent = claim.parents[j];
      expect(known.has(parent)).toBe(true);
      expect(parent).not.toBe(claim.number);
      if (j > 0) {
        expect(parent).toBeGreaterThan(claim.parents[j - 1]);
      }
    }
  }
}

describe('@patbeam/craft claim tree parser (EN / DE / FR)', () => {
  it('parses EN claim sets with ranges, lists, preceding claims, indented sub-steps, and flags malformed refs', () => {
    const claims = parseClaims(EN_SCALE_CLAIMS);
    assertClaimTreeInvariants(claims);

    expect(claims.map((c) => c.number)).toEqual([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);

    expect(claims[0]).toMatchObject({
      number: 1,
      isIndependent: true,
      parents: [],
      dependencyStatus: 'parsed',
    });
    expect(claims[1]).toMatchObject({
      number: 2,
      isIndependent: false,
      parents: [1],
      dependencyStatus: 'parsed',
    });
    expect(claims[2]).toMatchObject({
      number: 3,
      isIndependent: false,
      parents: [1, 2],
      dependencyStatus: 'parsed',
    });
    expect(claims[3]).toMatchObject({
      number: 4,
      isIndependent: false,
      parents: [1, 2, 3],
      dependencyStatus: 'parsed',
    });
    expect(claims[4]).toMatchObject({
      number: 5,
      isIndependent: false,
      parents: [1, 2, 3, 4],
      dependencyStatus: 'parsed',
    });
    expect(claims[5]).toMatchObject({
      number: 6,
      isIndependent: false,
      parents: [5],
      dependencyStatus: 'parsed',
    });
    expect(claims[6]).toMatchObject({
      number: 7,
      isIndependent: false,
      parents: [1, 2, 4, 5, 6],
      dependencyStatus: 'parsed',
    });
    // Claim 8 contains indented 1), 2), 3) sub-steps and a wrapped decimal "20.5 °C" — must NOT split!
    expect(claims[7]).toMatchObject({
      number: 8,
      isIndependent: true,
      parents: [],
      dependencyStatus: 'parsed',
    });
    expect(claims[7].text).toContain('20.5 °C');
    // Claim 9 depends on both method claim 8 and apparatus claims 1 or 2
    expect(claims[8]).toMatchObject({
      number: 9,
      isIndependent: false,
      parents: [1, 2, 8],
      dependencyStatus: 'parsed',
    });
    // Claim 10 reproduces the real EP23755468 drafting error ("as claimed in 8") -> MUST be unparsed!
    expect(claims[9]).toMatchObject({
      number: 10,
      isIndependent: false,
      parents: [],
      dependencyStatus: 'unparsed',
    });
  });

  it('parses DE claim sets with ranges, disjunctive refs, preceding claims, and German idioms', () => {
    const claims = parseClaims(DE_TERMINAL_CLAIMS);
    assertClaimTreeInvariants(claims);

    expect(claims.map((c) => c.number)).toEqual([1, 2, 3, 4, 5, 6, 7]);
    expect(claims.map((c) => ({ n: c.number, ind: c.isIndependent, p: c.parents, s: c.dependencyStatus }))).toEqual([
      { n: 1, ind: true, p: [], s: 'parsed' },
      { n: 2, ind: false, p: [1], s: 'parsed' },
      { n: 3, ind: false, p: [1, 2], s: 'parsed' },
      { n: 4, ind: false, p: [1, 2, 3], s: 'parsed' },
      { n: 5, ind: false, p: [4], s: 'parsed' },
      { n: 6, ind: false, p: [1, 2, 3, 4, 5], s: 'parsed' },
      { n: 7, ind: false, p: [1, 2, 3, 4, 6], s: 'parsed' },
    ]);
  });

  it('parses FR claim sets including both ASCII and typographic apostrophes', () => {
    const claims = parseClaims(FR_SENSOR_CLAIMS);
    assertClaimTreeInvariants(claims);

    expect(claims.map((c) => c.number)).toEqual([1, 2, 3, 4, 5, 6, 7]);
    expect(claims.map((c) => ({ n: c.number, ind: c.isIndependent, p: c.parents, s: c.dependencyStatus }))).toEqual([
      { n: 1, ind: true, p: [], s: 'parsed' },
      { n: 2, ind: false, p: [1], s: 'parsed' },
      { n: 3, ind: false, p: [1, 2], s: 'parsed' },
      { n: 4, ind: false, p: [1, 2, 3], s: 'parsed' },
      { n: 5, ind: false, p: [1, 2, 3, 4], s: 'parsed' },
      { n: 6, ind: false, p: [5], s: 'parsed' },
      { n: 7, ind: false, p: [1, 2, 3, 4, 5, 6], s: 'parsed' },
    ]);
  });

  it('never guesses: marks unparseable, qualified, self-referencing, reversed, or non-existent dependencies as unparsed', () => {
    const unparseableClaimSet = `
1. A valve assembly comprising a housing (12) and a seat (14).
2. The valve assembly according to the first claim, wherein the seat is elastomeric.
3. The valve assembly according to any preceding apparatus claim, further comprising a spring.
4. The valve assembly according to any preceding claim, except claim 2.
5. The valve assembly according to claim 5, wherein the housing is aluminum.
6. The valve assembly according to claims 4 to 2, wherein the spring is helical.
7. The valve assembly according to claim 99, wherein the valve is sealed.
8. The valve assembly according to claim 1 or any of the above claims.
9. Kontaktbaugruppe nach einem der vorhergehenden Verfahrensansprüche.
10. Dispositif selon la première revendication.
11. Dispositif selon l'une quelconque des revendications de procédé précédentes.
`;

    const claims = parseClaims(unparseableClaimSet);
    assertClaimTreeInvariants(claims);
    expect(claims).toHaveLength(11);

    expect(claims[0]).toMatchObject({
      number: 1,
      isIndependent: true,
      parents: [],
      dependencyStatus: 'parsed',
    });

    for (const dependent of claims.slice(1)) {
      expect(dependent.isIndependent).toBe(false);
      expect(dependent.parents).toEqual([]);
      expect(dependent.dependencyStatus).toBe('unparsed');
    }
  });

  it('handles cancelled claims and empty input cleanly', () => {
    expect(parseClaims('')).toEqual([]);
    expect(parseClaims('No numbered claims in this paragraph.')).toEqual([]);

    const withCancelled = `
1. A connector comprising a contact pin (10).
2. (cancelled)
3. The connector according to claim 1, wherein the pin is gold-plated.
`;
    const claims = parseClaims(withCancelled);
    assertClaimTreeInvariants(claims);
    expect(claims.map((c) => ({ n: c.number, ind: c.isIndependent, p: c.parents, s: c.dependencyStatus }))).toEqual([
      { n: 1, ind: true, p: [], s: 'parsed' },
      { n: 2, ind: true, p: [], s: 'parsed' },
      { n: 3, ind: false, p: [1], s: 'parsed' },
    ]);
  });

  it('calibration: rejects a broken parser that expands "claims 1 to 3" as only [1]', () => {
    const rangeFixtures = [
      {
        label: 'EN range',
        text: `1. Base.\n2. Sub A of claim 1.\n3. Sub B of claim 2.\n4. Combined of any one of claims 1 to 3.`,
      },
      {
        label: 'DE range',
        text: `1. Basis.\n2. Zusatz A nach Anspruch 1.\n3. Zusatz B nach Anspruch 2.\n4. Kombination nach einem der Ansprüche 1 bis 3.`,
      },
      {
        label: 'FR range',
        text: `1. Base.\n2. Variante A selon la revendication 1.\n3. Variante B selon la revendication 2.\n4. Ensemble selon l'une quelconque des revendications 1 à 3.`,
      },
    ];

    const verifyRangeExpansion = (parser: (src: string) => Array<{ number: number; parents: number[] }>) => {
      for (const fixture of rangeFixtures) {
        const result = parser(fixture.text);
        const claim4 = result.find((c) => c.number === 4);
        if (!claim4 || claim4.parents.join(',') !== '1,2,3') {
          return { passed: false, failedOn: fixture.label, got: claim4?.parents ?? [] };
        }
      }
      return { passed: true as const };
    };

    // Broken reference parser that only grabs the first integer after claim(s)/Ansprüche/revendications
    const brokenSingleNumberParser = (src: string) =>
      parseClaims(src).map((c) => {
        const firstNum = /(?:claims?|Anspr(?:uch|üche)|revendications?)\s+(\d+)/i.exec(c.text);
        return {
          number: c.number,
          parents: firstNum ? [Number.parseInt(firstNum[1], 10)] : [],
        };
      });

    // Calibration proof: broken parser MUST fail, real parser MUST pass
    expect(verifyRangeExpansion(brokenSingleNumberParser)).toEqual({
      passed: false,
      failedOn: 'EN range',
      got: [1],
    });
    expect(verifyRangeExpansion(parseClaims)).toEqual({ passed: true });
  });
});
