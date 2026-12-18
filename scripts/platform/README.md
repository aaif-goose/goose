# scripts/platform

Automatización de git/GitHub del fork `platform`. Gobernanza: los agentes no
pushean (hook global); main y upstream bloqueados; merge con OK humano.

- `setup-once.sh`: una vez, en tu terminal. Upstream solo-lectura, hooks del
  repo (encadenan los globales), `gh auth setup-git`, default repo = fork,
  habilita Actions, apaga los workflows de upstream salvo `platform-ci.yml`
  y ofrece el primer push de `platform`.
- `ship.sh`: por cambio. Push de la rama a origin y PR contra `platform`
  (`--watch` sigue el CI, `--auto-merge` fusiona solo si CI pasa).
- `protect-branches.sh`: una vez (opción E). `platform` exige los checks de
  Platform CI para fusionar PRs; `main` y `platform` sin force-push ni borrado;
  vos (admin) podés seguir pusheando directo. Habilita auto-merge en el repo.
- `hooks/pre-push`: bloquea upstream y `refs/heads/main`
  (`ALLOW_MAIN_PUSH=1` para forzarlo a mano).
- CI: `.github/workflows/platform-ci.yml` (fmt, clippy, tests goose + goose-cli).
