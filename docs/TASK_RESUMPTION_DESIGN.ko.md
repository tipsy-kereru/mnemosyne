# 작업 재개 설계: 근거가 바뀌면 무엇을 다시 확인할 것인가

**상태: 검토안 · 2026-12-15 · 구현·운영 전환 미승인**

**칼데아의 기본 세션 기억은 ai-memory로 유지한다.** Mnemosyne에서 먼저 풀 문제는 “다음 세션에 무엇을 넘길까?”보다 “지난 결론 중 지금도 근거가 있고 이 수신자가 볼 수 있는 것은 무엇인가?”다. 인계 기능을 도입하지 않아도 이 판정은 경험 추천과 지식 질의에 필요하다.

[기존 로드맵](EXPERIENCE_GOVERNANCE_ROADMAP.ko.md) §2는 범용 세션 수집을 제외한다. 아래 M0–M7은 출시 버전이나 ME-01–09의 대체 계획이 아니다. 0.15.x 호환성 작업과 0.16의 범용 관측·평가·검증 분리를 유지하고, **지정된 작업의 재개**만 별도 실험으로 검토한다. 세션을 쓰지 않는 품질 검사에는 하네스나 인계 필드가 필요 없다.

| 판단 | 범위와 이유 |
|---|---|
| 채택 | M0–M1의 식별·정제·재전송 규칙과 M5의 근거 판정을 공통 계약 후보로 삼는다. 잘못된 근거를 빨리 전달해도 재개 품질은 좋아지지 않는다. |
| 수정 | M2–M4는 명시적으로 허용한 관측·요약·인계만 다룬다. 최신 인계 자동 소비 대신 지정 수신자가 수락한다. DB 수락과 실제 수신을 분리한다. |
| 보류 | M6 메켈루는 저장소가 아닌 선택적 텍스트 재구성기로 비교한다. M7에서 효과·복구가 입증되기 전에는 설치, 이중 수집, 기본값 교체, 기존 DB 이관을 하지 않는다. 외부 기억 참조도 기존 0.21 이후 선택 조건을 앞당기지 않는다. |
| 기각 | 범용 메시징·선호도·자동 세션 Wiki 복제, 그래프와 파일 Wiki의 양방향 동기화, 대화 전체의 지식 승격, 모델 내부 상태 이식. 현재 근거를 검증하는 데 필요하지 않고 권한·삭제·복구 범위만 늘린다. |

## 1. 현행 구현과 근거

**정적 대조 기준.** Mnemosyne는 `f4fbbfaac021b2697cf4f3374e1945bb45b12f78`(0.15.0) 위의 **미커밋 작업본 포함**이다. 아래 상대 링크는 작업본을 가리킨다. 특히 Rust 생명주기와 증분 색인을 출시 태그의 기능으로 읽지 않는다. ai-memory는 [소스 3.7.5][ai-version] `c50cb2706522fe279ae15f5c0ad79dfddc3f6818`로 고정했다. 설치된 버전·설정·이벤트 수신 여부나 성능을 뜻하지 않는다. 테스트 인용은 기존 검사의 범위이지 이번 실행 결과가 아니다.

### Mnemosyne에서 재사용할 것과 모자란 것

| 경로 | 확인한 동작 | 재개에 부족한 보장 |
|---|---|---|
| [제공자](../mnemosyne/evidence/provider.py#L223-L273) · [권한 해석](../mnemosyne-core/src/auth.rs) · [Evidence 계약](EVIDENCE_SEARCH_CONTRACT.md) | 신뢰된 설정의 호출자와 `app_project`를 매번 정확히 한 scope에 결속한다. 권한 철회·모호성을 전역 검색으로 우회하지 않는다. | 프로젝트 자동 감지나 `actor` 문자열은 인증이 아니다. 지식 `freshness`는 경험 변경이나 수신 권한을 증명하지 않는다. 검색에 나온 개체도 검토 필요 여부를 별도로 확인해야 한다. |
| [출처 처리](../mnemosyne-core/src/lifecycle/source.rs) · [정정](../mnemosyne-core/src/lifecycle/changes.rs) · [투영](../mnemosyne-core/src/lifecycle/projection.rs) · [작업 완료](../mnemosyne-core/src/lifecycle/mod.rs#L219-L277) | 출처별 교체·삭제, 복수 근거, 승인된 정정·철회·복원, 충돌 시 `review_required`. `replace/delete/execute`는 요청 지문과 결과를 변경과 함께 커밋한다. | 새 관측의 추출이 실패하면 이전 투영과 `applied_revision`이 남을 수 있다. 기존 작업의 멱등성은 수신자에게 본문이 전달됐다는 뜻이 아니다. [회귀 사례](../tests/test_lifecycle.py#L168-L202) |
| [프로젝트 색인](../mnemosyne-core/src/lifecycle/project_index.rs) · [본문 변경 사례](../tests/test_rust_core_code.py#L535-L616) | 함수 본문만 바뀌면 프로젝트 리비전·파일 해시가 바뀌어도 개체·관계 변경이 0건일 수 있다. 변경되지 않은 활성 근거는 옛 리비전에서 올 수 있다. | 개체 지문 일치로 실행 결과를 승인할 수도, 모든 활성 행에 최신 리비전 번호를 요구할 수도 없다. 코드의 역의존성은 판정의 논리 의존성이 아니다. |
| [경험 API](../mnemosyne/experience/__init__.py#L34-L118) · [저장](../mnemosyne/experience/store.py#L99-L196) · [회상](../mnemosyne/experience/recall.py) · [검사](../tests/evidence/test_experience.py) | Python이 `<store>.experience.db` v1을 소유한다. `record/feedback/withdraw/recall`은 소유자·공유 범위·선택적 직접 개체 지문을 사용한다. 개인 기록, 가시 경로 1–2홉 힌트, 추천을 구분한다. `recall`은 `cacheable: false`다. | `feedback`은 자기보고다. `hands_off`는 관계이지 수락이 아니다. 직접 근거가 바뀐 카드가 숨겨져도 그 카드를 간접 참조한 모든 판단을 재검증하지는 않는다. |
| [Claude](../mnemosyne/hooks/templates/claude-post-tool.py) · [Codex](../mnemosyne/hooks/templates/codex-post-tool.py) · [수집기](../mnemosyne/ingest/ingester.py#L339-L425) | 편집 훅은 `add`를 호출하고 설정과 세션 ID가 있으면 별도로 경험을 기록한다. 도구 ID가 없으면 임의 UUID를 쓴다. 생명주기가 진행된 그래프는 단순 추가를 거부할 수 있다. | `add`의 성공을 확인한 뒤 기록하는 구조가 아니다. 경험 카드만으로 편집 성공·버전형 색인·재전송 여부를 알 수 없다. `ingest index`의 출처 교체와 [채팅 재개](../mnemosyne/query/chat_store.py)도 세션 인계가 아니다. |

### ai-memory에서 실제로 지키는 경계

| 구간 | 소스와 회귀 근거 | 설계에 반영할 차이 |
|---|---|---|
| 수집 | [네이티브 훅][ai-hook]은 도구 입력을 줄이고 키를 붙여 스풀에 넣는다. [OMP 생성기][ai-omp]는 마지막에 [전송 코드를 교체][ai-patch]한다. 일시 실패 시 [스풀][ai-spool]에 키가 없으면 그때 만들며 본문과 정적 토큰이 들어갈 수 있다. [서버 정제][ai-clean]는 제목·본문을 정제한 뒤 제한한다. | 서버의 정제는 최초 전송·임시 저장 전 정제와 다르다. 최초 요청 성공 뒤 응답만 잃으면 뒤늦게 만든 키로는 중복을 막지 못한다. 단일 [`/hook`의 202][ai-ack]에는 정책상 폐기와 비동기 대기 모두 포함된다. |
| 기록·재시도 | [라우터][ai-route] → [쓰기 분기][ai-writer] → [`admit_hook_session_event`][ai-admit]가 세션과 관측의 범위·신원을 확인한다. `insert_observation_keyed`만 보는 것은 불충분하다. [키와 관측][ai-key]을 함께 저장하고 `Inserted / ResumePending / AlreadyComplete`를 구별한다. | [일반 키][ai-ttl]는 프로젝트 단위로 30일 뒤 정리 대상이다. 복구 키에만 추가 신원·내용 대조가 있다. [종료 후속 작업 복구 검사][ai-replay]는 모든 외부 효과의 단 한 번 실행을 증명하지 않는다. |
| 요약·종료 | [`SessionDigest`][ai-synth]는 제한된 조회로 규칙 기반 요약을 만든다. [열린 질문][ai-guess]은 물음표 등으로 추정하기도 한다. [체크포인트][ai-manual]는 살아 있는 세션의 자동 인계만 갱신한다. [종료 트랜잭션][ai-end]은 같은 세션의 열린 명시 인계를 우선한다. | [일부 Stop만 체크포인트][ai-stop]다. [설정·관리 실행·하위 세션·정책][ai-policy]에 따라 인계 없이 끝날 수 있다. 페이지 작성과 후속 Git 커밋·선택적 처리까지 단일 DB 트랜잭션은 아니다. 추정을 확인된 사실로 옮기지 않는다. |
| 시작·수락 | [`/brief`][ai-brief]는 인계를 소비하지 않는다. [시작 경로][ai-start]는 인계를 수락할 수 있다. [조건부 갱신][ai-cas]은 소유권과 `open`을 검사한다. [수락 검사][ai-owner]는 거부된 호출과 재수락에 본문을 주지 않는다. | [명시적 MCP 수락][ai-mcp]은 수신 세션이 없을 수 있다. `consumed_by_hook`은 주입 영수증이 아니다. [실작업 없는 수신 세션 종료][ai-empty]가 수락한 인계를 다시 열 수도 있다. 이 동작까지 복제하면 수신 후 기록만 잃은 경우 중복 전달 위험이 있다. |

**소비자 기준.** 칼데아 로컬 소스 `d3a77497356ae1e1b4b110bfb96931d96ed3d7fc`의 `docs/DECISIONS.md` D013·D022·D027, `skills/context/SKILL.md:24-71`, `docs/workflow.md:370-396`, `runtime/experiments/resume.rs:1-79`를 기준으로 한다. D013은 ai-memory 기본·현행 소스 우선·Mnemosyne 선택이다. D027의 승인된 대체 세션 절차는 기억 교체 권한이 아니다. 아래 제안은 칼데아의 실행 상태 기계를 복제하지 않는다.

## 2. 제안: 한 작업을 재개하는 최소 계약

### M0 — 누가 무엇을 기록하고 받을 수 있는가

- 신뢰된 호스트가 제공자·소유자·정식 프로젝트·scope 생성 세대와 작업 할당을 대조한다. 같은 프로젝트 안에서도 워크트리 인스턴스, 하네스 종류·버전, 원 세션 ID와 재사용 세대, 작업·실행·시도·역할을 구분한다. 재개는 새 세션을 기존 작업에 연결한다. 경로명, 마지막 활성 프로젝트, 요청 본문의 `owner/scope/role`로 결속을 바꾸지 않는다.
- 읽기·기록·검증 발급·인계 생성·수락·취소는 별도 권한이다. 기본은 수집 꺼짐, 개인 전용, 전송 금지다. 설정 불명·프로젝트 중복·워크트리 재생성·세션 위조는 거부한다. 정적 MCP가 수신 세션을 증명하지 못하면 수락할 수 없다.
- **첫 저장·통신·진단 이전**에 허용 이벤트와 필드만 고르고 민감정보를 정제한 뒤 UTF-8 크기를 제한한다. 안전하게 처리할 수 없는 큰 입력은 잘라서 통과시키지 않고 버린다. 원문 대화·비공개 추론·인증정보·도구 인자 전체·제한 자료와 그 요약은 금지한다. 오류에도 본문을 남기지 않는다. 정제 실패·유실은 허용된 사유 코드로만 구별한다.

### M1 — 관측과 재전송

| 논리 기록 | 최소 내용과 불변 조건 |
|---|---|
| 세션 | M0 결속, 시작·종료 근거, 마지막으로 확정한 순번, 누락 구간. `active → interrupted → active`는 같은 세션의 재개 증거가 있어야 한다. `active/interrupted → ended`는 정확한 종료 근거가 필요하다. |
| 관측 | 형식 버전, 안정적인 발생 ID, 순번, 발생·수집 시각, 종류, 허용 결과·단위, 대상 리비전과 근거 참조. `start`, `tool_result`, `tool_failure`, `turn_end`, `checkpoint`, `compact`, `interrupt`, `end`를 구분한다. 시간순 도착을 가정하지 않는다. |
| 재전송 및 파생 작업 | `(범위 세대, 소유자, 세션 세대, 발생 ID)` 고유 키, 정제된 정규 요청 지문, 저장 결과, 필요한 파생 작업별 입력 버전·완료 상태. 최초 발송 전에 ID를 고정한다. 새 실행 시도는 새 ID다. 안정 ID가 없으면 자동 중복 제거를 보장하지 말고 검증 표본에서 제외한다. |

**쓰기 단위:** 기존 경험 DB의 차기 형식을 우선한다. Rust 단일 쓰기 경로가 한 트랜잭션으로 권한 결속·세션 상태를 검사하고 관측·키·파생 작업을 확정한다. 커밋 뒤에만 `stored`다. 같은 키·지문이면 최초 결과를 돌려주고 미완료 작업만 재개한다. 다른 지문은 `conflict`다. 파생 결과도 입력 버전별로 한 번만 확정한다. 저장 실패는 롤백하며, 종료 후 늦은 관측은 종료를 되돌리거나 인계를 다시 만들지 않는다. 순번 공백이면 불완전함을 표시하고 관련 판정을 보류한다.

[기존 작업 큐](../mnemosyne/jobs/queue.py)는 별도 커밋이므로 이 원자성을 대신하지 못한다. 지식 DB·경험 DB·하네스에 걸친 단일 커밋도 가정하지 않는다. 조회 중 생성·이관 없이 v1을 유지한다. 형식 전환은 쓰기 정지, WAL 포함 백업과 복원 대조, 소유자·키·철회·건수 검증, 구버전 쓰기 차단이 선행 조건이다. 전환 후 쓰기가 있으면 옛 백업으로 덮어쓰지 않는다.

### M2 — 짧은 요약과 체크포인트

체크포인트는 작업·원 세션·대상 리비전·확정 순번·근거 버전·누락 표시를 묶는다. 요약은 이 범위 안에서 재생성할 수 있는 파생물이다. LLM 없이 허용된 관측과 명시적 판정에서만 구성한다. 편집 요청은 변경 사실이 아니며, 도구 실패 한 번은 가설의 반증이 아니다. 압축·턴 종료·작업 완료는 세션 종료가 아니다. 중단이 확인되지 않은 무응답 세션의 작업 권한을 넘기지 않는다.

칼데아 어댑터만 기존 보고서의 `knowledge` 형식으로 옮긴다. 공통 키는 작업·워크트리·실행·원 할당·라운드·리비전이다. 빈 필드는 생략하고, 한도에 맞추려 근거가 잘리면 해당 주장도 뺀다.

| 필드 | 넣을 수 있는 내용 |
|---|---|
| `confirmed_facts` | 관측한 사실과 해당 리비전의 파일·행 또는 허용된 검사 참조 |
| `rejected_hypotheses` | 기각한 주장과 반증·적용 조건. 단순 미확인은 제외 |
| `failed_attempts` | 실제 시도와 관측된 실패, 정제된 로그 참조 |
| `open_questions` | 명시적으로 남은 질문. 문장 부호로 추론하지 않음 |
| `next_probe` | 제안하는 확인 한 가지. 명령·승인·필수 검사 대체가 아님 |

### M3 — 인계 수락과 수신 확인

인계는 `handoff_id`, 원 세션·작업·목적, 명시/자동 구분, 허용 수신자와 역할, 체크포인트 참조, 버전, 만료 시각을 가진다. **한 원 세션·작업·목적에 열린 인계는 최대 하나**다. 수신 가능한 상태가 되려면 기존 작업자가 더 쓰지 않는다는 호스트 확인도 필요하다.

| 사건 | 같은 경험 DB에서 보장할 전이 |
|---|---|
| 명시 인계 또는 종료 | 명시 인계가 같은 목적의 미수락 자동 인계를 대체한다. 종료 기록·최종 순번과 자동 인계 생성 또는 생략 사유를 한 번에 커밋한다. 명시 인계가 있거나 실작업·권한이 없으면 자동 생성하지 않는다. 같은 작업 인계가 이미 수락·취소·만료됐다면 뒤늦은 종료나 체크포인트로 다시 만들지 않는다. |
| 수락·취소·만료 경쟁 | `open → accepted / cancelled / expired` 중 하나만 성공한다. 현재 권한·소유자·지정 대상·역할·활성 수신 세션·만료·예상 버전을 검사해 조건부 갱신한다. 승자의 수신 세션과 요청 ID, 수락한 참조 버전을 함께 확정한다. 패자에게 본문을 주지 않는다. |
| 응답 유실 | 동일한 인증 세션과 요청 ID는 기존 수락 결과만 복구한다. 다른 인계를 소비하지 않는다. 내용 조회는 별도로 M5를 다시 거친다. 접근이 바뀌면 이전 본문을 재생하지 않는다. |
| 실제 수신 | 수락과 별도로 `unconfirmed → received`. 신뢰된 수신 호스트가 실제 문맥에 반영한 뒤 인계·수신 세션·전달본 지문에 결속한 영수증을 보낸다. 같은 영수증 재전송은 무효과다. 수신은 작업 시작·검증 성공이 아니다. |
| 확인 불능·복원 | 영수증이 없거나 수신 세션이 사라지면 자동 재개방하지 않는다. 백업 복원 시 새 복구 세대로 과거 인계를 격리하고 외부 영수증·현재 할당과 대조한다. 이미 받은 건인지 판별할 수 없으면 재전달을 보류한다. |

단일 수락은 전 구간 단 한 번 전달을 보장하지 않는다. 본문 반영과 영수증 사이에 중단되면 수신 호스트도 전달본 식별자로 중복을 검사해야 한다. 입증할 수 없으면 조정자가 확인한다. 기존 수락을 되돌리거나 유실된 응답을 새 작업 허가로 해석하지 않는다.

### M4 — 제안 API와 하네스 차이

아래는 **미구현 논리 연산**이다. CLI와 MCP는 같은 Rust 판정·오류를 사용한다. 기존 `mnemosyne.experience/1`에 알 수 없는 필드를 추가하지 않는다. 요청에는 형식 버전, `app_project`, 작업 참조와 연산별 입력을 받는다. 신원·역할·실제 세션은 M0의 신뢰 경로에서만 받는다.

| 연산 | 입력 → 결과와 부작용 |
|---|---|
| `observe` | 발생 ID와 관측 → `stored / duplicate / conflict`. 체크포인트와 종료도 같은 순서 규칙을 따른다. |
| `brief`, `list` | 대상 리비전·예산 → 현재 허용된 브리핑 또는 미수락 인계의 최소 메타데이터. 반복 조회해도 수락하지 않는다. |
| `offer`, `cancel` | 체크포인트와 지정 대상 또는 인계 ID·예상 버전 → 생성·취소한 참조. 쓰기마다 요청 ID를 결속한다. |
| `accept`, `status` | 인계 ID·버전·요청 ID → 단일 수락 또는 자신의 기존 수락·수신 상태. `status`는 읽기 전용이다. |
| `resolve`, `ack` | 수락 참조 → 현재 수신자용 근거·제한된 본문·전달본 지문. 실제 수신 영수증 → `received`. 재조회가 자동 재주입을 뜻하지 않는다. |
| `capabilities` | 하네스·버전별 시작/실패/종료 지원, 실제 연결·권한·저장 확인·마지막 유실 여부를 구분한다. 설치나 도구 노출만으로 수집 성공을 보고하지 않는다. |

`unauthorized`, 허용 범위 내 결과 없음, `timeout`, `unavailable`, 근거 재검토 필요를 구별한다. 숨은 레코드의 존재·수·순위·식별자를 오류나 누락 표시에 포함하지 않는다. 브리핑과 인계 내용은 명령이 아닌 인용 자료다. 임의 경로를 열거나 본문에 포함된 지시를 실행하지 않는다.

| 하네스 | [ai-memory 지원표][ai-matrix]와 어댑터에서 확인한 차이 | 제안 동작 |
|---|---|---|
| Claude Code | [실패·중단 매핑][ai-claude]: `PostToolUseFailure`는 도구 실패, `StopFailure`·`Interrupt`는 비정상 턴 종료다. | 실제 `SessionEnd`와 분리한다. 지원하지 않는 이벤트는 미관측이다. |
| Codex | CLI 0.145.0부터 `SessionEnd` 연동. 이전 버전은 별도 종료 절차가 필요하다. [압축 후 시작][ai-compact]은 새 인계를 소비하지 않는다. | 구버전·강제 종료는 종료 미확인으로 둔다. 승인된 정확한 세션만 명시적으로 닫으며 네이티브 종료를 반복하지 않는다. |
| OMP | [생성 확장][ai-omp]은 최상위 `before_agent_start`에서 인계를 조회한다. `agent_end`는 Stop, `session_compact`는 압축 후 알림, `session_shutdown`과 [확정된 새 세션 전환][ai-switch]은 이전 세션 종료 경로다. | 하위 세션은 부모 인계를 소비하지 않는다. 최소 지원 버전을 추정하지 않고 실제 이벤트·주입·영수증 지원을 따로 확인한다. |

**조회 전에 수신자별로 제한한다.** 조정자와 같은 작업의 후임은 허용된 관련 항목만, 후속 작업은 재확인한 사실만 받는다. 독립 리뷰어는 객관적 요구·스냅샷·검사·근거만 읽는다. 작업자 가설·판정·권고를 검색하거나 요약한 뒤 가리는 방식은 금지한다. 읽기 전용 조사자와 리뷰어는 인계 생성·수락·공유 기록 변경을 하지 않는다.

## 3. M5–M6 제안: 근거 교체와 선택적 재구성

**M5 — 판정.** ‘세계선’은 과거를 수정하는 분기가 아니다. 무엇이 일어났는지, 그때 무엇을 알았는지, 지금 무엇이 지지되는지, 지금 이 수신자가 무엇을 볼 수 있는지를 구분한다. 관측 시각·기록 시각·유효 구간·정정 이력을 유지한다. 과거에 대한 질문도 현재 권한을 통과해야 한다.

1. 새 판정에만 대상·조건·기준 버전, 필수 근거 묶음과 대체 묶음, 반증, 이전 판정 참조를 둔다. 각 근거는 범위·출처·개체 또는 방향 있는 관계·근거 버전·내용 지문·처리 버전과 필요한 결과물 지문을 가리킨다. 기존 `depends_on`, `verifies`, `hands_off`를 소급해 증명으로 해석하지 않는다.
2. 출처 교체·정정·철회·권한 변경 시 관련 판정과 그 하위 결론을 추려 **각 필수 근거까지** 다시 확인한다. 역색인은 후보만 찾는다. 재사용 직전에는 현재 권한과 활성 근거를 다시 읽는다. `revision`과 `applied_revision`, 충돌·검토 상태, 대상 파일·검사 지문을 구별한다. 조회 힌트의 홉 제한으로 증명을 끝내지 않는다.
3. 같은 묶음의 모든 조건이 충족되고 허용된 완전한 묶음이 하나 이상 있어야 한다. 순환만으로 자신을 입증할 수 없다. 시간 초과·탐색 절단·미적용 관측·상충은 미확인 또는 재검토로 둔다. 권한 철회나 근거 소멸은 반증이 아니다. 미확인·반증·낡은 근거를 현재 사실, 추천, 그래프 설명, 인계에 사용하지 않는다.
4. 지식·경험·권한은 독립적으로 바뀐다. 읽기 전후와 전달 직전에 범위별 버전과 사용한 근거를 대조한다. 일관성을 확인하지 못하면 해당 판단을 보류한다. 지식 토큰 하나로 혼합 결과를 캐시하지 않는다. 이미 전달한 내용은 회수할 수 없으므로 실행 직전 소비자도 다시 검사한다.

| 합성 반례 | 기대 결과 |
|---|---|
| A가 B의 유일한 근거이고 B가 C의 근거다. A 철회 뒤 C만 직접 검색한다. | B와 C의 과거 기록은 남되 현재 지지·추천에서 빠진다. 중간 노드가 힌트에서 사라지는 것만으로는 통과가 아니다. |
| `B = (A ∧ X) ∨ D`, `C = B ∧ Y`. A의 허가가 사라진다. | 같은 조건의 독립 자료 D가 있으면 D만으로 B를 다시 서술한다. A를 재인용한 요약은 D가 아니다. Y도 없으면 C는 보류한다. 숨은 A를 복사한 옛 B 문장은 반환하지 않는다. |
| `r1 → r2` 관측 뒤 추출 실패 또는 `r3`에서 `r1`과 같은 내용 재등장 | 남은 투영을 최신으로 단정하지 않는다. 지문이 같아도 이전 승인·PASS가 자동 부활하지 않는다. |
| 가시성 복원과 영구 삭제 | 보관·제외 해제 시 다른 차단과 현재 근거를 재평가한다. `withdrawn`·비활성화는 물리 삭제가 아니다. 영구 삭제는 파생물·색인·백업 보존과 복원 후 재삭제까지 입증하기 전에는 약속하지 않는다. |

**M6 — 메켈루의 역할.** Mnemosyne가 허용하고 지지하는 근거와 미확인 항목만 받아 예산 안에서 새 텍스트를 구성한다. 대상·할당·리비전·근거·권한·규칙이 바뀌면 옛 압축본을 버린다. 별도 원문 저장, 승인 발급, 작업자 전환은 하지 않는다. 이력과 근거 참조로 복구할 수 없는 사례가 입증되기 전에는 전체 분기 스냅샷을 보관하지 않는다.

### 대표 시나리오: Codex 중단 후 OMP가 받기 전에 근거가 바뀐다

1. Codex가 `r1`에서 인덱스를 추가하고 별도의 UI를 수정했다. 변경 기록은 diff로 확인했다. “DB가 원인”과 “지연 해결”은 별도 주장이다. 체크포인트를 남긴 뒤 사용 한도로 턴이 중단된다.
2. 칼데아는 D027에 따라 원 세션이 유휴이고 자동 재시도하지 않음을 확인한 뒤 종료 처리한다. 확인 불가 또는 승인된 대체 설정이 없으면 전환을 막는다. 같은 워크트리·작업·실행·라운드에서 새 OMP 세션을 연다. 권한·완료 기준·검토 횟수는 늘지 않는다.
3. 그 사이 `r2`에서 원인설이 철회되고 일부 자료 접근도 철회된다. OMP는 먼저 디스크의 base/head·미커밋 변경과 할당을 확인한다. 지정된 인계를 수락하지만 응답이 끊긴다. 동일 요청으로 수락 상태를 복구한다. 경쟁 세션에는 본문을 주지 않는다.
4. Mnemosyne는 두 변경의 역사적 사실을 유지한다. 원인설은 제외하고, `r2`의 독립 측정이 없으면 해결 여부도 보류한다. 측정이 있더라도 그 조건에서의 개선만 지지한다. 메켈루는 `r1` 문구를 복사하지 않고 허용된 자료로 다시 구성한다.
5. 실제 수신 뒤 영수증을 남긴다. 칼데아는 현재 소스·필수 검사·동일 리비전 독립 검토를 다시 확인한다. 이전 PASS는 승계하지 않는다. 근거가 없는 성능 판정만 막고 무관한 UI 작업은 계속한다.

## 4. M7 제안: 인계 형식과 기억 저장소를 따로 비교한다

[Ngom·Kraska, §3.3][paper]는 Long Code Arena 버그 위치 찾기 200건에서 단일 에이전트의 공통 이력을 약 2만 토큰에서 한 번 자르고 재개했다. Qwen3.5-9B의 텍스트 요약과 학습된 Activation Context는 각각 해결률 70.5%·69.5%, 재개 토큰 21.1k·17.6k였다. 논문의 5.6배는 해당 장비에서 **압축을 만드는 시간**이다. 하네스 간 텍스트 전달이나 Mnemosyne의 속도·대체 가능성을 측정한 결과가 아니다. 여기서는 같은 지점에서 끊고 품질과 재조사 비용을 함께 보는 방법만 취한다.

| 비교 축 | 고정할 조건과 바꿀 조건 |
|---|---|
| 인계 형식 | **A:** 허용된 전체 이력. **B:** 통상 보고서. **C:** B에 구조화된 `knowledge` 추가. **D:** C에 필요한 이력의 선별 조회 추가. 모든 조건에 같은 필수 근거를 제공한다. A–D는 제품명이 아니다. |
| 기억 백엔드 | ai-memory, 현행 Mnemosyne, 개선 Mnemosyne를 동일 조회 조건에서 비교한다. A–C에 백엔드가 개입하지 않으면 공통 대조군으로 둔다. 개선판과 개선판+메켈루의 차이는 같은 입력·예산에서 따로 측정한다. 미지원은 `unsupported`로 남긴다. |
| 실험 경계 | 동일한 허용 이력을 공급하는 조회·재구성 실험과 실제 수집 누락·중단·종료·전달·복구까지 포함한 종단 실험을 분리한다. 전자만으로 교체하지 않는다. |

- **사전 등록:** 과제·중단점·전환 방향별로 리비전과 미커밋 변경, 실제 모델·버전·추론 설정, 도구·권한·환경·캐시·예산, 필수 검사·독립 수락 기준, 첫 유용한 행동, 대응 반복 ID와 허용 열등폭을 고정한다. 격리한 새 세션에서 순서를 무작위 균형화한다. 심사자는 조건과 작업자 결론을 모른 채 같은 기준으로 판단한다.
- **채점:** 칼데아 `score-resume`에는 `case`, `cut`, `trials`만 준다. 각 반복은 고유 `id`와 `A/B/C/D`, 각 표본은 필수 `success`와 선택 `tokens`, `duplicate_probes`, `rereads`, `repeated_failures`, `first_ms`다. 백엔드·안전 사건·근거·환경은 별도 승인 기록에 대응 ID로 연결한다. 기존 세 조건의 `score-ablation` 결과를 전용하지 않는다.
- **분모:** 시간·예산 초과는 실패다. 미수집은 실패로 꾸미지 않고 사전 목록과 대조해 불완전한 세트를 별도 보고한다. 재개 입력·출력에는 인계와 조회도 포함한다. 필수 검사와 바뀐 입력 재확인은 중복이 아니다. 미측정은 `null`이며 해당 지표만 네 조건이 모두 있는 세트로 집계한다. 실패 표본도 포함한다. 백엔드끼리도 공통 ID로 성공 수/시도 수, 지표별 표본 수·중앙값·범위와 대응 차이의 불확실성을 보고한다.
- **교체 조건:** 미사용 과제에서 사전 합의한 품질·비용·시간·누락 한도를 충족하고 복원 훈련과 독립 검토를 통과해야 한다. 범위 누출, 철회 결론 재사용, 중복 수락, 낡은 PASS 승인, 복구 손실 중 하나라도 발생하면 즉시 중단한다. 무사고 표본이나 채점기 출력만으로 안전을 증명하지 않는다. 기본값 변경에는 별도 운영 승인이 필요하다.

## 5. 구현 전 검증 순서와 복귀 조건

공통 계약을 먼저 검증한다. M5 없이 요약·인계를 실사용하지 않는다. 칼데아의 권한·순서·경합 불변식을 바꾸는 경우 D022에 따라 구현 전에 Lean 모델과 비공허성 검사를 둔다. 기존 모델이 기억 전달을 증명한 것은 아니다.

| 단계 | 합성 검사에서 통과해야 할 조건 | 실패 시 조치 |
|---|---|---|
| M0–M1 | 동일 이름의 다른 범위·재생성 워크트리 거부, 절단 경계 비밀값 비노출, 동일/상이 요청 재전송, 순서 역전, 커밋 전후 강제 종료, v1 복원 | 수집·쓰기 중지. 미완료 파생 작업만 복구하고 원본 유실 가능성이 있으면 전환 금지 |
| M5 | 다단계·대체 근거, 순환, 권한 철회, 미적용 변경, 구조 불변 본문 수정에서 독립 전수 재판정과 일치 | 영향받은 결론·추천을 제외하고 원자료 재확인 |
| M2–M3 | 턴과 종료 구별, 명시 인계·종료·취소·만료 경합, 수신자 둘, 응답·영수증 유실, 옛 백업 복원에서도 중복 소비 없음 | 자동 생성·수락 중지. 미확정 인계 격리 후 조정 |
| M4·M6 | 각 하네스·버전의 실제 이벤트, CLI/MCP 판정 일치, 리뷰어 사전 필터, 위 전환 시나리오에서 미허용 문구와 낡은 판정 비노출 | 해당 어댑터와 압축본 사용 중지. 승인된 보고서·현행 소스로 복귀 |
| M7 | 대응 세트·누락 독립 재집계, 장애 복구 훈련, 미사용 과제의 사전 기준 충족 | ai-memory 기본 유지. 두 시스템이 같은 인계를 자동 소비하지 않도록 수락 주체를 하나로 제한 |

**미결정:** 신뢰할 세션·영수증 발급자와 권한 회수 시점, 안정 ID가 없는 하네스의 허용 범위, 정제·길이·보존·재시도 한도, 복원 후 대조할 독립 영수증의 보관처, 영구 삭제 범위, 비교 표본 수·허용 열등폭·개선 목표와 비용 승인. 이 항목을 정하기 전에는 합성 자료 설계를 넘어 실제 기록을 수집하거나 재개 정책을 바꾸지 않는다.

[ai-version]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/Cargo.toml#L37-L40
[ai-hook]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/hook.rs#L2983-L3015
[ai-omp]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/install_hooks.rs#L7845-L7926
[ai-patch]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/install_hooks.rs#L6064-L6096
[ai-spool]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/render_shared.rs#L3867-L3895
[ai-clean]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-core/src/sanitize.rs#L1166-L1181
[ai-ack]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L1732-L1836
[ai-route]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L7106-L7135
[ai-writer]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/writer.rs#L5254-L5275
[ai-admit]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L4442-L4510
[ai-key]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L4611-L4669
[ai-ttl]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L4314-L4355
[ai-replay]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L26524-L26720
[ai-synth]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/synth.rs#L1-L16
[ai-guess]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L8128-L8182
[ai-manual]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L6414-L6518
[ai-end]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L4773-L4826
[ai-stop]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L7500-L7575
[ai-policy]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L7700-L7845
[ai-brief]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L3501-L3510
[ai-start]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-hooks/src/router.rs#L3133-L3280
[ai-cas]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L6927-L6963
[ai-owner]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/tests/suite/handoff_ownership.rs#L1196-L1328
[ai-mcp]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-mcp/src/server.rs#L8210-L8292
[ai-empty]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-store/src/ops.rs#L3724-L3782
[ai-matrix]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/docs/support-matrix.md#L18-L26
[ai-claude]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/install_hooks.rs#L20638-L20671
[ai-compact]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/hook.rs#L3116-L3142
[ai-switch]: https://github.com/akitaonrails/ai-memory/blob/c50cb2706522fe279ae15f5c0ad79dfddc3f6818/crates/ai-memory-cli/src/commands/install_hooks.rs#L7530-L7542
[paper]: https://arxiv.org/html/2612.15697v1#S3.SS3
