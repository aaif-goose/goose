> Evaluador: Kimi (`moonshotai/kimi-k3.1-pro`) vía opencode, agente `plan` en solo lectura, 17 dic 2026. Implementador: DeepSeek (`deepseek-v4-pro`). Insumos: proposal, design, spec, tasks, `git diff platform` de `crates/`, salidas del gate y `tool_approval.rs`. Texto del evaluador sin editar.

# Evaluación `add-audit-inspector`

**Alcance:** PASS indica cumplimiento por inspección estática y pruebas aportadas; no implica verificación E2E.

## 1. Spec: requisitos y escenarios

| Elemento | Veredicto | Evidencia / motivo |
|---|---|---|
| **R1. Cada tool request queda registrado** | **PASS** | Un objeto JSON por request, un único `write_all` por batch (`diff.patch:136-164`). Inspección anterior a la decisión/ejecución (`tool_approval.rs:43-57`). |
| R1-S1. Dos requests → dos líneas y Allow | **PASS** | `test_records_two_requests_and_preserves_existing_lines`; 2 resultados Allow y 2 líneas nuevas (`diff.patch:268-303`). |
| R1-S2. Directorio y archivo creados | **PASS** | `create_dir_all` + `create(true)` (`diff.patch:80-89`); `test_missing_parent_directory_is_created`. |
| R1-S3. Líneas anteriores preservadas | **PASS** | Apertura `append(true)` (`diff.patch:84-88`); primer test comprueba línea `"existing"` intacta. |
| **R2. Formato de línea** | **PASS** | Campos requeridos en `json!`; timestamp RFC3339 y SHA-256 hexadecimal (`diff.patch:112-117,136-164`). |
| R2-S1. Campos presentes y parseables | **PASS** | Primer test valida JSON, sesión, ids, nombre, RFC3339 y hash hex de 64 caracteres. |
| R2-S2. Mismos argumentos → mismo hash | **PASS** | `test_arguments_are_hashed_not_written` compara ambos hashes (`diff.patch:305-337`). |
| R2-S2b. Request malformado → nombre/hash `null` | **PASS** | Rama `Err(_) => (None, None)` (`diff.patch:140-149`); `test_malformed_request_is_recorded_with_nulls`. |
| **R3. Nunca escribir argumentos crudos** | **PASS** | Sólo se serializa su hash; argumentos no entran en la línea (`diff.patch:140-164`). |
| R3-S1. Secreto y `echo` ausentes | **PASS** | `test_arguments_are_hashed_not_written` comprueba ambas ausencias. |
| **R4. Lista de aprobación** | **PASS** | Lectura por llamada, split por coma, trim, descarte de vacíos y coincidencia exacta (`diff.patch:91-103,184-220`). No depende de `GooseMode`. |
| R4-S1. Herramienta listada → RequireApproval | **PASS** | `test_approval_list`; mensaje contiene `developer__shell`. |
| R4-S2. Herramienta no listada → Allow | **PASS** | Mismo test verifica `developer__text_editor` → Allow. |
| R4-S3. Parámetro ausente → Allow | **PASS** | Mismo test elimina la variable y comprueba Allow para ambos requests. |
| **R5. Fail-closed ante error de escritura** | **PASS** | Error de directorio/apertura/escritura → log de error y `Ok(Vec<Deny>)`, nunca `Err` (`diff.patch:166-182`). |
| R5-S1. Ruta no escribible → Deny y no ejecución | **PASS** | `test_unwritable_path_denies_every_request`; `Deny` se transforma en `ApprovalDecision::Deny` (`tool_approval.rs:58-76`). La cascada de tests con tools rechazadas confirma además el bloqueo efectivo (`gate.md:5-6`). |
| **R6. Audit registrado primero** | **PASS** | `AuditInspector::new()` es el primer `add_inspector` (`diff.patch:13-20`). |
| R6-S1. Orden de registro | **PASS** | Test ampliado exige `inspector_names()[0] == "audit"` y conserva los demás (`diff.patch:21-41`); gate dirigido verde. |

## 2. Tasks

| Task | Veredicto | Evidencia / motivo |
|---|---|---|
| **1.1** Módulo, estructura y declaración | **PASS** | Struct, constructores, trait y `pub mod` presentes (`diff.patch:49-137,430-439`). Clippy all-targets compila sin errores. |
| **1.2** Escritura y formato JSONL | **PASS** | Implementación y tests de formato, privacidad y malformed correctos. |
| **1.3** Fail-closed | **PASS** | `test_unwritable_path_denies_every_request`; retorna `Ok`, Deny para todo el batch. |
| **1.4** `GOOSE_AUDIT_ASK` | **PASS** | `test_approval_list`; comportamiento conforme para listadas, no listadas y variable ausente. |
| **1.5** Tests unitarios | **PASS** | 6/6 `audit_inspector` pasan (`gate.md:4`), incluidos los cinco casos pedidos y malformed adicional. |
| **2.1** Registro primero | **PASS** | `diff.patch:13-20`. |
| **2.2** Test de registro | **PASS** | Comprueba primero `audit` y añade comprobación de `egress`; test dirigido verde (`gate.md:4`). |
| **3.1** `cargo fmt --check` | **PASS** | Exit 0 (`gate.md:2`). |
| **3.2** Clippy `-D warnings` | **PASS** | Exit 0 (`gate.md:3`). |
| **3.3** Suite completa dentro de baseline | **FAIL** | 92 fallos frente a baseline 26; con `GOOSE_PATH_ROOT`, 88 y todavía ~62 de `state_machine` (`gate.md:5-10`). |
| **4.1** Sesión real: auditoría y privacidad | **NOT VERIFIED** | No hay evidencia de sesión real ni inspección del `audit.jsonl` producido. |
| **4.2** Sesión real: aprobación en Auto | **NOT VERIFIED** | No hay ejecución real con `GOOSE_AUDIT_ASK`. |

## 3. Defectos, por severidad

### 1. Alta — Audit oculta el mensaje de aprobación de seguridad

La afirmación de `design.md:10` de que el merge no depende del orden es **incompleta/falsa para el prompt**.

- Audit se registra primero y devuelve siempre un resultado, normalmente `Allow` (`diff.patch:184-220`).
- `tool_approval.rs:80-86` toma el **primer resultado con el mismo request id** y sólo extrae prompt si ese resultado es `RequireApproval(Some(_))`.
- El `Allow` inicial de Audit impide alcanzar el posterior `RequireApproval(Some("Security Alert…"))`.
- Resultado observado: prompt esperado con `"Security Alert"`, obtenido `"dangerous shell "` (`gate.md:7`).

No se demuestra bypass de aprobación: la petición sigue necesitando confirmación. La regresión es la pérdida del aviso de seguridad, contraria a “no cambiar otros inspectors”.

También queda por cubrir el solape `GOOSE_AUDIT_ASK` + alerta de seguridad: elegir simplemente el primer `RequireApproval` haría que Audit pudiera seguir ocultando el aviso.

### 2. Alta, bloqueante para gate — Suite fuera de baseline y entorno no hermético

- Con state dir no escribible, Audit deniega prácticamente todos los tools de los tests de agente (`gate.md:5-6`). El Deny es el comportamiento acordado; el defecto es no aislar esos tests.
- Exportar `GOOSE_PATH_ROOT` no basta: otros tests mutan el entorno concurrentemente y vuelven los fallos (`gate.md:9`).
- Ejecutando `state_machine` aislado queda además la regresión determinista anterior (`gate.md:7`).
- Riesgo asociado: ejecutar estos tests contra un HOME real puede introducir requests sintéticos en el audit real; hacen falta rutas de estado aisladas por test.

## 4. Desviaciones de `design.md`

| Decisión | Evaluación |
|---|---|
| **D-26** | **Sin desviación.** SHA-256 de `serde_json::to_vec`, `None` → `{}`, hex minúsculo; no escribe argumentos. |
| **D-27** | **Sin desviación.** Fallo de escritura → `Ok` con Deny por request y un `tracing::error!`. |
| **D-A** | **Cumple.** Buffer único, append, creación de padre y un `write_all`. |
| **D-B** | **Desviación menor:** `with_path` está además bajo `#[cfg(test)]` (`diff.patch:75-78`). Sin efecto en producción. |
| **D-C** | **Cumple en la ruta normal.** En fallo de escritura retorna antes de leer `GOOSE_AUDIT_ASK`; desviación literal sin efecto observable porque todo queda Deny. |
| **D-D** | **Cumple.** Resultado por request, malformed → Allow y nulls, confidences correctas. El Allow explícito revela el defecto de selección de prompt. |
| **D-E** | **Registro cumple; justificación no.** El merge de Allow/Deny/approval es independiente del orden, pero la selección del mensaje en `tool_approval.rs:80-86` sí depende de él. Deben corregirse `design.md:10,66-68`. |

## 5. Veredicto final: **FAIL**

Cambios mínimos:

1. Corregir `tool_approval.rs:80-86` para que el `Allow` inicial de Audit no elimine prompts posteriores. Mantener la precedencia de mensajes preexistentes y usar el `RequireApproval` de Audit como fallback; cubrir también el solape Audit + seguridad.
2. Hacer hermético el state dir de la suite, preferiblemente con rutas temporales aisladas por test. No “resolverlo” cambiando Deny por Allow/`Err` ni moviendo Audit detrás.
3. Repetir la suite completa hasta dejar únicamente los fallos nombrados en DT-02; repetir fmt y clippy.
4. Ejecutar y documentar 4.1 y 4.2 en sesiones reales.
5. Corregir en design.md la afirmación sobre independencia del orden.

**Decisión de arquitectura:** no necesaria para estos cambios si restauran el comportamiento previo manteniendo D-D, D-E y D-27. Sí la requerirían alternativas como registrar Audit después, suprimir sus resultados Allow, relajar fail-closed o establecer una política nueva de prioridad de prompts en lugar de preservar la anterior.
