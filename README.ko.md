# Mnemosyne Knowledge Graph

AI 에이전트를 위한 로컬 우선, API 비용 제로의 지식 메모리 시스템. **일상 생활**, **코딩**, **법률**의 세 가지 도메인에서 지속적이고 복합적인 지식을 제공합니다.

Google의 Gemini Universal Temporal Knowledge Graph 연구를 기반으로 하며, Andrej Karpathy의 통찰을 따릅니다: *"Obsidian은 IDE이고, 언어 모델은 프로그래머이며, 위키는 코드베이스입니다."*

> 영문 문서는 [README.md](README.md)를 참고하세요. · 전체 매뉴얼: [MANUAL.ko.md](MANUAL.ko.md) · 바이너리 설치: [docs/BINARY_INSTALL.md](docs/BINARY_INSTALL.md) · [개발 로드맵: Rust 중심의 지식·경험 검증](docs/EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

## 이름의 기원

**므네모시네**(그리스어: Μνημοσύνη)는 그리스 신화의 **기억의 여신**으로, 하늘의 신 우라노스와 대지의 여신 가이아 사이에서 태어난 티탄 신족입니다. 제우스와 아홉 날을 보내며 학예의 여신들인 **아홉 무사이(Mousai·Muses)**의 어머니가 되었고, 그녀의 이름은 영단어 *memory*(기억)의 어원이 됩니다. 그리스의 저승에는 망각의 강 레테(Lethe)와 마주한 **므네모시네의 못**이 있어, 그 물을 마신 자는 죽음 너머에서도 모든 것을 기억한다고 전해집니다. 로마 신화에서는 경고와 기억을 관장하는 유노의 별칭 **모네타(Moneta)**와 동일시되었으며, 유노 모네타 신전에서 동전을 주조한 데서 *money*(돈)라는 단어의 어원이 되었습니다.

*Fate/Grand Order*에서 **MNEMOSYNE**(자립관측형 존재증명 시스템・므네모쉬네, 自立観測型存在証明システム・ムネーモシュネー)는 칼데아 보안기구의 하위 시스템으로, 레이시프트 도중 인간 관측자가 마스터의 존재를 관측할 수 없을 때 마스터의 존재를 독립적이고 자동으로 증명하기 위해 설계되었습니다. 마술의 눈(Mystic Eyes)을 장착한 투구를 쓰고 레오나르도 다 빈치의 모습을 취한 이 시스템은, 마스터의 유일한 관측자가 되기를 원합니다. 관측이 대상의 존재를 정하는 세계에서, 관측자가 곧 존재의 증거입니다.

이 프로젝트는 신화를 두 가지 의미로 이어받습니다. 지식 그래프는 잊히지 않고 복리로 쌓이는 에이전트의 **기억**이며, 동시에 에이전트가 수행한 작업과 결정, 그리고 맥락이 실제로 일어났음을 증명하는 **관측적 존재 증명 시스템**입니다.

## 품질 상태

| 메트릭 | 상태 |
|--------|--------|
| 테스트 | 860+ 통과 |
| 타입 안전성 | mypy 0 에러 |
| 린트 | ruff 0 위반 |
| 경고 | 0 pytest 경고 |
| 커버리지 | 81%+ |
| SPEC | 27+ 완료 (LONGDOC·NLQUERY·PACKAGE·FOLLOWUP 반영) |

## 아키텍처

```
Raw Source Layer (불변)
       ↓
Wiki Layer (Markdown + [[wiki-links]])
       ↓
Schema Layer (CLAUDE.md / AGENTS.md)
       ↓
Knowledge Graph (SQLite)
```

**4계층 추출 파이프라인:**

| 계층 | 기술 | 비용 | 하드웨어 |
|-------|-----------|------|----------|
| 결정론적 | Tree-sitter AST, SpaCy | $0 | CPU 전용 |
| 시맨틱 | GLiNER2 NER, REBEL | $0 | CPU / 소형 GPU |
| 합성 | Llama-3-8B / GPT-4o | 선택적 | GPU / 클라우드 |
| Wiki | Markdown + wiki-links | $0 | 모두 |

## 설치

두 가지 설치 경로가 있습니다. **대부분의 사용자는 바이너리를 권장** — Python, pip, 가상환경이 전혀 필요 없습니다.

### 옵션 A: 단일 바이너리 (Python 불필요)

`mnemosyne` CLI는 CPython을 내장한 자체 완결형 바이너리로 플랫폼별로 제공됩니다. [GitHub Releases](https://github.com/tipsy-kereru/mnemosyne/releases)에서 다운로드하거나 원라인 설치 스크립트를 사용하세요:

```bash
# Linux + macOS (curl | sh)
curl -fsSL https://github.com/tipsy-kereru/mnemosyne/releases/latest/download/install.sh | sh

# Windows (PowerShell 5.1+)
iwr https://github.com/tipsy-kereru/mnemosyne/releases/latest/download/install.ps1 -UseBasicParsing | iex
```

- 설치 경로: `~/.local/bin/mnemosyne` (Linux/macOS) 또는 `%LOCALAPPDATA%\Programs\mnemosyne\` (Windows). `MNEMOSYNE_INSTALL_DIR`로 재정의 가능 (예: `MNEMOSYNE_INSTALL_DIR=$HOME/bin`).
- 기존 설치가 있으면 덮어쓰지 않습니다. 강제하려면 **플래그는 curl이 아니라 설치 스크립트용** — `sh -s --`나 환경변수로 전달: `curl ... | sh -s -- --force` 또는 `MNEMOSYNE_FORCE=1 curl ... | sh`. (`curl ... --force | sh`는 `--force`를 설치 스크립트에 전달하지 않습니다.)
- 설치 전 `SHA256SUMS.txt`로 SHA256 검증, 불일치 시 중단.
- 릴리스 지원 플랫폼: **linux-x86_64, darwin-arm64, windows-x86_64**.
  Windows는 Python 설치가 필요 없는 단일 EXE입니다. Linux arm64와 macOS x86_64는 배포하지 않습니다. [설치 세부 사항](docs/BINARY_INSTALL.md#windows-build-and-runtime)을 참고하세요.
- macOS/Windows 바이너리는 **미서명**. macOS Gatekeeper 차단 시 한 번 실행: `xattr -d com.apple.quarantine /usr/local/bin/mnemosyne`.
- Windows 11 **Smart App Control**은 미서명 EXE를 차단하며 SmartScreen의 "실행" 우회가 적용되지 않습니다. 대신 Python 환경에서 실행하세요: [Windows Smart App Control](docs/BINARY_INSTALL.md#windows-smart-app-control).
- 바이너리 크기는 플랫폼별 릴리스 산출물을 확인하세요. Windows는 PyInstaller, Linux/macOS는 보조 런타임 파일을 포함하는 PyOxidizer를 사용합니다.
- SLM(GLiNER2)과 PDF 파싱은 **선택 기능이나 사이드카 확장으로는 아직 게시되지 않음** — `mnemosyne extension install` 레지스트리 저장소가 아직 게시되지 않았습니다 (ISSUE-0011, 후속 릴리즈 예정). 현재는 pip 경로로 설치: `pip install "mnemosyne-kg[semantic]"` (GLiNER2) 또는 `[deterministic]` / `[all]`.

전체 세부 사항, cosign 서명 검증, man 페이지, 문제 해결은 [docs/BINARY_INSTALL.md](docs/BINARY_INSTALL.md)를 참고하세요.

### 옵션 B: pip로 GitHub에서 설치 (Python 3.11+, 파워 유저)

**요구 사항:** Python 3.11 이상 (3.13 권장).

```bash
# GitHub에서 최신 버전 설치
pip install "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# ingest extras로 (LLM 추출, URL 가져오기)
pip install "mnemosyne-kg[ingest] @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# 결정론적 추출로 (tree-sitter, 제로 LLM)
pip install "mnemosyne-kg[deterministic] @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# 전체
pip install "mnemosyne-kg[all] @ git+https://github.com/tipsy-kereru/mnemosyne.git"
```

설치 후 CLI 명령을 사용할 수 있습니다:

```bash
mnemosyne --version       # 설치 확인
mnemosyne add --help      # 파일, URL 또는 텍스트 수집
mnemosyne query --stats   # 그래프 통계
mnemosyne wiki doctor     # 위키 건강 상태 확인
```

### 업데이트

```bash
# pip
pip install --upgrade "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"

# uv
uv pip install --upgrade "mnemosyne-kg @ git+https://github.com/tipsy-kereru/mnemosyne.git"
```

### 에이전트 연동 (Claude Code / Codex / 기타)

Mnemosyne은 세 가지 상호 보완적 경로로 AI 코딩 에이전트와 연동됩니다. 워크플로우에 맞는 것을 설치하세요.

**1. 자동 동기화 훅** — 에이전트가 코드를 고치면 위키가 자동으로 따라갑니다.

`mnemosyne config hook install`은 PostToolUse 훅을 설치하여, 에이전트의 모든 `Write`/`Edit`이 `mnemosyne add <file>`을 트리거하고 그래프 + 위키를 갱신합니다. 지원 대상: `git`(post-commit), `claude`(Claude Code `settings.json`), `codex`, `gemini`, `copilot`.

```bash
mnemosyne config hook install              # git + claude (기본)
mnemosyne config hook install claude codex # 대상 지정
mnemosyne config hook status               # 설치된 훅 확인
mnemosyne config hook remove claude        # 특정 대상 제거
```

**2. 에이전트 스킬** — Claude Code에서 `/mnemosyne`으로 명시적 수집/쿼리/추출.

```bash
mnemosyne config skill install                       # ~/.claude/skills/mnemosyne/ (Claude Code)
mnemosyne config skill install --target agents       # ~/.agents/skills/ (프레임워크 범용)
mnemosyne config skill install --force               # 재설치
mnemosyne config skill install --path ~/my-agent/skills
```

**3. MCP 서버** — 대화 중 호출 가능한 15+ 도구 (읽기, 쓰기, 위키 유지보수, NL ask/chat).

```bash
mnemosyne mcp serve                            # 서버 시작
mnemosyne mcp install --client claude-desktop  # 설정 조각 인쇄
mnemosyne mcp install --client hermes
mnemosyne mcp install --client openclaw
```

**개발 중인 프로젝트의 전형적 설정:**

```bash
cd ~/my-project
mnemosyne add . --domain coding     # 현재 코드에서 그래프 + 위키 시딩
mnemosyne config hook install claude       # 에이전트 편집 시 자동 동기화
mnemosyne mcp install --client claude-desktop
```

이후 Claude Code가 프로젝트를 편집하면 위키가 실시간으로 유지되고, MCP 도구나 `/mnemosyne` 스킬로 *"authenticate를 호출하는 함수는?"* 같은 질문을 할 수 있습니다. Codex는 `mnemosyne config hook install codex`로 같은 자동 동기화를 얻습니다 (훅 전용; Codex에서 질의하려면 `mnemosyne` CLI를 직접 호출).

전체 참조는 [MANUAL.ko.md §3.8](MANUAL.ko.md#38-에이전트-연동--훅-스킬-mcp)을 보세요.

### 소스에서 (기여자용)

```bash
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne

# 코어만
pip install -e .

# 결정론적 추출로 (tree-sitter)
pip install -e ".[deterministic]"

# 시맨틱 추출로 (GLiNER2, torch)
pip install -e ".[semantic]"

# 개발 (린트, 타입 확인, 테스트)
pip install -e ".[dev]"

# 전체
pip install -e ".[all]"
```

### Extras

| Extra | 포함 항목 | 사용 사례 |
|-------|----------|----------|
| `deterministic` | tree-sitter, SpaCy | 제로-LLM 코드 추출 |
| `semantic` | GLiNER2, torch, transformers | 로컬 SLM 엔티티 추출 |
| `ingest` | requests, anthropic, httpx | URL 가져오기, LLM 기반 추출 |
| `all` | deterministic + semantic | 전체 로컬 추출 |
| `dev` (dependency-group) | pytest, ruff, tree-sitter, all ingest deps | 기여 |

## 빠른 시작

```bash
# 1. GitHub에서 설치
pip install "mnemosyne-kg[all] @ git+https://github.com/tipsy-kereru/mnemosyne.git"
# 또는 로컬 클론에서:
# pip install -e ".[all]"

# 2. 지식 그래프 및 LLM Wiki에 소스 추가
mnemosyne add ./notes/meeting.md --domain daily
# graph  → ~/mnemosyne/graph/knowledge.db
# wiki   → ~/mnemosyne/wiki/{index.md,log.md,sources/,entities/}

# 3. 지식 그래프 쿼리
mnemosyne query --stats
mnemosyne query --query "search:authenticate"
mnemosyne query --query "entity:function[parse_config]"

# 4. 프로젝트에서 코드 엔티티 추출
mnemosyne extract src/ --domain coding --format json

# 5. 위키 건강 상태 확인
mnemosyne wiki doctor
```

## CLI 참조

### 최상위 명령

| 명령 | 설명 |
|---------|-------------|
| `mnemosyne --version` | 패키지 버전 표시 |
| `mnemosyne query --stats` | 그래프 통계 |
| `mnemosyne query --query "search:term"` | FTS5 퍼지 검색 (순위 결과) |
| `mnemosyne extract <path>` | 파일 또는 디렉터리에서 엔티티 추출 |
| `mnemosyne add <target>` | 파일, 디렉터리, URL 또는 `--text` 조각 수집 |
| `mnemosyne update <path>` | 변경된 파일에서 그래프 및 LLM Wiki 증분 새로 고침 |
| `mnemosyne wiki <subcommand>` | Markdown LLM Wiki 검사 및 유지 관리 |
| `mnemosyne mcp serve` | AI 에이전트 통합을 위한 MCP 서버 시작 |
| `mnemosyne-slack <subcommand>` | 공개 Slack 채널 수동 수집 및 검색 (격리 저장소) |
| `mnemosyne lifecycle <command>` | 출처 근거 교체, 승인된 정정·가시성 변경, 장애 복구 |
| `mnemosyne experience <record\|recall\|feedback\|withdraw>` | 선택형 에이전트 작업 기록과 협업 경험 검색 |

### 터미널 그래프 보기

```bash
mnemosyne graph view
mnemosyne graph view --mode combined --app-project demo --provider-config coder.json --collaborator reviewer
```

첫 명령은 기존 지식 그래프를 그대로 엽니다. `--app-project`를 지정하면 세 화면
모두 권한이 있는 해당 범위로 제한됩니다. `--provider-config` 대신
`MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG`를 사용할 수 있습니다.

- `F1` Knowledge: 프로젝트의 지식과 관계
- `F2` Experience: 내 작업과 최대 두 단계까지 연결된 협업 요약. 참여자마다
  `--collaborator`를 반복하세요. `@`는 역할입니다.
- `F3` Combined: 내 작업에서 현재 유효한 `entity_ids` 근거로 `supported_by`를 표시합니다.

상단 모드 버튼을 클릭해도 전환됩니다. `/`로 이름·에이전트·역할·결과를 검색하고,
`Enter`로 노드를 선택하면 관계 방향을 볼 수 있습니다. 화면은 로드 당시의
스냅샷입니다. 모드를 바꾸거나 `F5`를 누르면 권한과 데이터를 다시 읽으며,
접근이 거부되면 종료합니다. 원문·파일 경로는 경험 화면에 표시하지 않습니다.

### 기존 지식과 에이전트 경험 함께 쓰기

기존 DB·세션·위키는 이관하지 않습니다. `experience record`는 그래프 옆의
`<DB 파일명>.experience.db`에만 기록합니다. `experience recall`은 허가된
프로젝트의 기존 인용(`knowledge`)과 본인 기록(`segments`), 관계 요약(`hints`),
경험에서 얻은 권고(`insights`)를 구분해 반환합니다. 기존 대화를 임의로
에이전트 소유로 바꾸거나 전역·상하위 범위로 검색을 넓히지 않습니다.

[근거 검색 제공자 설정](docs/EVIDENCE_SEARCH_CONTRACT.md)을 사용합니다.
신뢰하는 운영자가 에이전트마다 별도 설정 파일의 `effective_caller`를 지정하고,
협업자 전원에게 같은 `app_project`와 `scope_id`의 유효한 권한을 부여하세요.
설정 파일과 두 DB는 해당 로컬 서비스만 읽고 쓸 수 있게 보호하세요.
파일에 직접 접근하는 사용자를 서로 격리하는 기능은 아닙니다.

```bash
# step.json은 아래 형식입니다. 파일 대신 - 로 표준 입력도 받습니다.
mnemosyne experience record step.json --provider-config coder.json
mnemosyne experience recall --app-project demo --query "캐시" --provider-config coder.json
mnemosyne experience feedback --app-project demo --id "seg:..." --outcome success --provider-config coder.json
mnemosyne experience withdraw --app-project demo --id "seg:..." --provider-config coder.json
```

```json
{
  "app_project": "demo", "task_id": "issue-41", "segment_id": "edit-1",
  "role": "developer", "event_type": "patch", "brief": "캐시 갱신 조건 수정",
  "trigger": "캐시 변경", "recommendation": "권한 철회 후에도 재검증한다"
}
```

- `task_id`는 협업자가 공유하는 작업 ID입니다. 같은 소유자·작업·`segment_id`의
  동일 입력은 중복 저장하지 않습니다. 결과는 기본 `pending`이며 소유자만
  `success`, `failure`, `rejected`로 바꾸거나 철회할 수 있습니다. 철회는 물리 삭제가 아닙니다.
- 기본은 비공개입니다. `share_with: ["reviewer"]`로 지정한 상대에게만 요약·역할·결과·
  협업 규칙을 공유하세요. `raw`와 `artifact_ref`는 소유자에게만 반환됩니다.
  검토자는 같은 작업에 `share_with: ["coder"]`와
  `links: [{"type":"feedback","target":"seg:..."}]`를 사용해 앞선 기록에 연결합니다.
  `target`은 앞서 반환된 실제 `id`입니다. 검색할 때 현재 협업자를
  `--collaborator reviewer`로 지정하세요. 여러 명이면 옵션을 반복합니다.
- `entity_ids`에 기존 근거 ID를 넣으면 근거가 변경·제외될 때 해당 경험도 검색에서 빠집니다.
  두 개 이상 서로 다른 작업에서 성공한 조건·권고 또는 반복된 작업 관계만 권고 후보입니다.
  실패와 오래된 근거는 가중치가 낮아집니다. 현재 근거가 과거 권고보다 우선합니다.
- `MNEMOSYNE_EXPERIENCE_PROVIDER_CONFIG`를 서버 환경에 설정하면 같은 DB에서
  `mnemosyne_experience_record`, `_recall`, `_feedback`, `_withdraw` 도구를 사용할 수 있습니다.
  Claude·Codex 파일 편집 훅은 이 설정과 `MNEMOSYNE_EXPERIENCE_PROJECT`가 모두 있고
  이벤트에 `session_id`가 있을 때만 도구명과 경로를 비공개 `pending`으로 남깁니다.
  기존 파일 동기화는 유지됩니다. 바이너리로 설치한 이전 훅은 다시 설치해야 합니다.

### 출처 생명주기 계약

`lifecycle`은 추출을 마친 자료를 반영하는 로컬 공통 API입니다. 모든 명령은
`--db-path`를 명시해야 합니다. 원본 읽기·LLM 호출·Slack 인증·커넥터 예약
실행은 이 명령이 수행하지 않습니다. [요청 JSON 전체 규격](README.md#source-lifecycle-api)을
참조하세요.

`SQLITE_DRIVER_FORMAT = 1`을 지원하는 [선택적 Rust 코어](docs/RUST_CORE_GUIDE.ko.md)는
기존 SQLite 연결에서 `rusqlite`로 그래프 쓰기와 생명주기 트랜잭션을 실행합니다.
Python SQLite의 확장 로딩 지원이 필요합니다. 첫 투영 때 추적 테이블·인덱스·
트리거를 추가하고, 이후에는 영향받는 대상과 연결된 관계를 갱신합니다.
투영 형식 2·3은 변경 범위가 넓으면 전체 투영으로 전환합니다.
`GRAPH_READ_FORMAT = 2`에서는 같은 연결에서 Rust가 개체·관계·이력 조회,
검색과 경로 탐색을 수행합니다. 호환 코어가 없으면 Python으로 조회합니다.
별도 [mnemosyne-native CLI](docs/RUST_CORE_GUIDE.ko.md#독립-그래프-cli)는 Python 없이
로컬 그래프 생성·조회·쓰기와 `lifecycle apply`, `status`, `inspect`를 처리합니다.
`apply --wiki-root`로 Wiki까지 발행하고 `lifecycle rebuild`로 복구할 수 있습니다.
`graph backup --db-path 파일`은 백업만 만들고, `graph migrate --db-path 파일`은
생명주기 도입 전 그래프를 백업한 뒤 이관합니다.
`project register 경로 --db-path 파일`은 프로젝트와 루트 스코프를 함께 등록합니다.
`scope` 명령으로 토픽과 중첩 세션을 관리하고 계층을 탐색할 수 있습니다.
`ingest index 경로 --db-path 파일`은 모델 없이 로컬 Markdown·텍스트를 색인합니다.
본문 조각과 이력을 저장하고 생명주기 추적을 시작하므로 **별도 그래프**를 사용하세요.
[로컬 문서 색인 안내](docs/RUST_CORE_GUIDE.ko.md#로컬-문서-색인)를 참고하세요.
`mnemosyne-native ingest extract ./src`는 Python 없이 코드 선언을 출력합니다.
별도로 초기화한 그래프에 `ingest index ./src --code --db-path ./code.db`를 실행하면
[모듈·선언·의존성·호출 관계](docs/RUST_CORE_GUIDE.ko.md#코드-색인)를 검색할 수 있습니다.
등록한 루트에서 `ingest index 경로 --code --project-graph --db-path 파일`을 실행하면
[파일 간 심벌과 의존성](docs/RUST_CORE_GUIDE.ko.md#프로젝트-의존성-그래프)을 연결합니다.
삭제·제외된 파일도 반영하므로 `--dry-run`으로 변경 영향 범위를 먼저 확인하세요.
`ingest watch 경로 --db-path 파일`은 시작할 때 전체를 대조하고 이후 파일 변경을 모아 반영합니다.
Ctrl-C로 종료합니다. [상주 감시 안내](docs/RUST_CORE_GUIDE.ko.md#상주-감시)를 참고하세요.
기본 설치와 독립 실행 파일에는 NetworkX가 필요 없습니다. Python 경로 탐색·통계와
경험 회상도 그대로 동작합니다. Python에서 `kg.nx_graph`를 직접 쓸 때만
`pip install "mnemosyne-kg[networkx]"`로 추가하세요. 소스에서는 `pip install -e ".[networkx]"`를 씁니다.
이 호환 그래프에는 범위 필터가 없으므로 범위 제한이 필요하면 조회 API를 사용하세요.
투영 형식 3은 첫 접근 전까지 캐시 갱신을 생략합니다.
명령 변경이나 수동 이관은 필요하지 않으며,
거부되거나 실패한 쓰기를 Python으로 재시도하지 않습니다.

```bash
mnemosyne lifecycle apply observe.json --db-path ./knowledge.db
mnemosyne lifecycle apply extracted.json --db-path ./knowledge.db --wiki-root ./wiki
mnemosyne lifecycle status --db-path ./knowledge.db
mnemosyne lifecycle inspect source meeting:123 --db-path ./knowledge.db
mnemosyne lifecycle inspect entity project:alpha --db-path ./knowledge.db
mnemosyne lifecycle rebuild --db-path ./knowledge.db --wiki-root ./wiki
```

- **교체:** `observe`로 안정적인 `source_id`와 현재 버전을 등록한 뒤 `replace`로
  완전한 근거 집합을 반영합니다. 같은 출처에서 사라진 정보만 현재 근거에서
  제외하고 다른 출처의 지지는 유지합니다. 부분 추출·유효하지 않은 관계는
  반영하지 않습니다. 명시적 삭제 신호 또는 범위·관측 경계가 있는 완료된
  목록 대조만 `delete`의 근거가 됩니다.
- **순서:** 양의 정수 `revision`은 커넥터가 검증한 원본 관측 순서입니다.
  해시·이벤트 도착 순서·사건 시각으로 임의 생성하지 않습니다. 반영 직전
  원본과 처리 규칙을 재검사하고, DB에서도 `revision`, `source_version`,
  `content_hash`, `extractor_version`, `ontology_version`을 원자적으로 대조합니다.
  `A → B → A`, 같은 해시의 새 규칙 재처리, 늦은 구버전 결과를 구분합니다.
- **사용자 변경:** 신규 메모는 `kind: user-note` 출처와 `note_text`로 보존합니다.
  수정은 정확한 새 근거·본문을 묶은 `revise-note` 승인이 필요합니다.
  `correct`는 원문을 바꾸지 않는 개체/관계 속성의 별도 정정 기록이며,
  `effective_scope: {"kind":"claim"}`으로 대상 주장과 scope를 명시합니다.
  새 정정은 이전 정정의 `supersedes`를, 철회는 `retract`의 `record_id`를 지정합니다.
  재수집과 충돌하면 정정은 유지되고 검토 상태가 남습니다.
- **보관·복원:** `archive`와 `exclude`는 개체·관계·출처의 복구 가능한
  가시성 기록입니다. `restore`는 특정 기록 하나를 해제하고 현재 근거로
  재평가합니다. 이동·재수집·재시작·위키 재생성으로 해제되지 않습니다.
  영구 삭제 명령은 제공하지 않습니다.
- **승인:** `approve`에 대상·scope·변경 내용·`expected_generation`·actor를
  결속하고 `execute`에서 재검사합니다. 사이에 상태가 바뀌면 재승인이
  필요합니다. 이 API는 신뢰된 로컬 호출자용이며, actor 문자열 자체가
  원격 사용자 인증이나 실제 승인 증거는 아닙니다. 봇 어댑터가 인증과
  명시적 동의를 먼저 집행해야 합니다.
- **복구:** 그래프·근거·적용 버전·작업·체크포인트·사용자 기록·위키 갱신
  필요 상태가 `BEGIN IMMEDIATE`와 `synchronous=FULL`로 함께 확정됩니다.
  같은 요청과 `job_id`는 재시도할 수 있으며 다른 요청에 ID를 재사용하면
  거부됩니다. 위키 실패 시 `graph_committed: true`와 dirty 상태를 보고하고,
  원본 재추출 없이 확정 그래프에서 다시 생성합니다.

기존 DB는 마이그레이션 전에 WAL을 포함한 SQLite 백업
`*.pre-lifecycle-<unique-id>.bak`을 만들고 무결성을 검사합니다.
출처를 분해할 수 없는 기존 병합 정보는 `legacy:unattributed` 근거로
보존하므로, 새 출처 교체만으로 해당 과거 정보를 자동 제거하지 않습니다.
생명주기 사용을 시작한 DB에는 버전 없는 기존 `ingest add/update`를 거부합니다.
자동 커넥터 연결 전에 안정적 원본 ID와 순서가 있는 요청으로 전환해야 합니다.

현재 위키는 DB 식별자·세대가 붙은 그래프 파생 `index.md`입니다.
기존 생성 페이지와 그 안의 수동 메모는 `.lifecycle-history/`로 이동해
보존하며 현재 답변 근거로 읽지 않습니다. 위키를 답변에 쓰는 코드는
`read_current_wiki(kg, wiki_root)`를 사용해야 합니다. dirty·다른 DB·구세대
파일은 거부됩니다. 일반 그래프 질의는 오래된 위키로 우회하지 않습니다.
`inspect`는 숨긴 근거·변경 기록도 보여 주는 운영자용 이력 조회입니다.

합성 검증: `python -m pytest tests/test_lifecycle.py -q`.
실제 회의·메일·노트 커넥터와 채팅 권한 검증은 별도 연결 단계입니다.

### `mnemosyne-slack` (격리된 Slack 저장소)

Slack 대화는 수동으로 별도 테이블에 수집되며 **의도적으로 지식 그래프에
넣지 않습니다** — `mnemosyne query`와 MCP 도구는 이 내용을 절대 반환하지
않습니다. `mnemosyne-slack query`가 유일한 조회 경로입니다.

```bash
mnemosyne-slack source register --team-id T123 --channel-id C456 --scope-id work
mnemosyne-slack sync      --source-id slack:T123:C456 --connector live
mnemosyne-slack reconcile --source-id slack:T123:C456 --since <ts> --connector live
mnemosyne-slack query     --source-id slack:T123:C456 --grep "배포 실패"
mnemosyne-slack status
```

공개 채널만 지원합니다. 비공개 채널·DM·외부 공유 채널은 메시지를 가져오기
전에 거부됩니다. 봇 토큰은 `MNEMOSYNE_SLACK_BOT_TOKEN` 환경변수에서만 읽고
디스크나 로그에 기록하지 않으며, 최소 스코프는 `channels:read`,
`channels:history`, `users:read`입니다. 그보다 넓은 권한의 토큰은 거부됩니다.

> **이번 릴리스에서 실제 워크스페이스 접근은 차단되어 있습니다.**
> `--connector live`는 종료 코드 5로 거부되며, 코드에서 의도적으로 게이트를
> 열어야 활성화됩니다. 그전까지는 픽스처와 루프백 목 서버로만 동작합니다.
> [`docs/SLACK_INTEGRATION_CONTRACT.ko.md`](docs/SLACK_INTEGRATION_CONTRACT.ko.md) 참조.

### `mnemosyne add` 옵션

| 옵션 | 기본값 | 설명 |
|--------|---------|-------------|
| `--text TEXT` | — | 파일/URL 대신 인라인 텍스트 조각 수집 |
| `--domain {coding,daily,legal}` | `daily` | 수집 도메인 |
| `--scope-id ID` | — | 수집된 엔티티에 명명된 범위 연결 |
| `--source-channel CHANNEL` | `cli` | 수집 소스 태그 |
| `--dry-run` | 해제 | 그래프에 쓰기 없이 추출 미리 보기 |
| `--wiki-root PATH` | `~/mnemosyne/wiki` | LLM Wiki 루트 디렉터리 |
| `--no-wiki` | 해제 | 지식 그래프만 업데이트, 위키 페이지 건너뛰기 |
| `--wiki-excerpts` | 해제 | 위키 페이지에 제한된/편집된 소스 발췌 포함 (명시적 옵트인) |

기본 데이터 경로: `~/mnemosyne/raw/`, `~/mnemosyne/wiki/`, `~/mnemosyne/graph/knowledge.db`

## MCP 서버

Mnemosyne은 AI 에이전트 통합을 위한 MCP 서버를 제공합니다:

```bash
# MCP 서버 시작
python -m mnemosyne.mcp

# 또는 CLI를 통해
mnemosyne mcp serve

# 설치 도우미 (MCP 클라이언트용 구성 조각 인쇄)
mnemosyne mcp install --client claude-desktop
mnemosyne mcp install --client hermes
mnemosyne mcp install --client openclaw
```

**15개의 MCP 도구**를 사용할 수 있습니다:
- **읽기**: mnemosyne_search, mnemosyne_query, mnemosyne_get_entity, mnemosyne_list_entities, mnemosyne_stats, mnemosyne_wiki_status, mnemosyne_wiki_lint
- **쓰기**: mnemosyne_add, mnemosyne_extract, mnemosyne_update, mnemosyne_create_entity, mnemosyne_update_entity, mnemosyne_create_relation
- **위키 유지 관리**: mnemosyne_wiki_rebuild, mnemosyne_wiki_prune

**삭제 없음 계약**: MCP 서버는 데이터를 삭제하지 않습니다. `mnemosyne_update_entity`는 시간적 버전을 추가(entity_history)하고, `mnemosyne_wiki_prune`은 툼스톤 레코드만 생성합니다.

**전송**: 직접 Python 가져오기(프로세스 내 KnowledgeGraph + Handlers 재사용, 별도의 `mnemosyne serve` 필요 없음).

## 성능 튜닝

Mnemosyne는 지식 베이스 확장을 위한 네이티브 쓰기 성능 최적화를 제공합니다.

### 1. SQLite WAL(Write-Ahead Logging) 및 Normal 동기화
SQLite 데이터베이스는 WAL 저널링과 완화된 동기화를 사용하여 원본 소스 수집 중 데이터베이스 삽입/업데이트 속도를 높입니다.
*   읽기와 쓰기가 동시에 서로를 차단하지 않습니다.
*   기본 SQLite 연결 `timeout`은 잠금 시간 초과 실패를 방지하기 위해 `30s`로 상향되었습니다.

### 2. 잠금 오프로딩(MNEMOSYNE_LOCK_DIR)
순차 쓰기 잠금은 안전하게 처리됩니다. 디스크 잠금 지연(특히 느린 HDD 또는 네트워크 볼륨)을 방지하려면 잠금 경로를 `/tmp`(메모리 기반 `tmpfs` RAM 디스크)로 리디렉션하십시오:
```bash
export MNEMOSYNE_LOCK_DIR=/tmp
```

### 3. Rust 코어 (`mnemosyne-core`)

소스 설치 시 Rust 확장은 선택 사항입니다. 지원하는 릴리스 바이너리에는 포함됩니다.
호환되는 확장(`WIKI_INDEX_FORMAT = 1`)이 있으면 일반 Wiki의 `index.md`를 Rust로 구성합니다.
확장이 없거나 이전 형식이면 Python이 구성합니다. 파일 선택과 수동 메모 보존은 Python이 담당합니다.
Evidence·경험·프로젝트 뷰는 제공자 설정을 매번 읽고, `resolve_grants`가 있는 코어에서는 Rust로 권한을 판정합니다.
확장이 없거나 구형이면 Python이 판정합니다. 로컬 그래프·DB의 범위 필터로 권한을 부여할 수는 없습니다.

저장소 루트에서 개발용 가상환경을 활성화하고 Rust 도구 체인을 설치한 뒤:

```bash
python -m pip install maturin
python -m maturin develop --release --manifest-path mnemosyne-core/Cargo.toml
python -m pytest -q tests/test_rust_core_db.py tests/test_rust_core_graph.py tests/test_rust_core_integration.py
```

[코어 가이드](docs/RUST_CORE_GUIDE.ko.md) · [호환성 및 전환 기준](docs/EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

## 핵심 기능

- **제로 API 비용**: Tree-sitter AST 구문 분석(6개 언어), NLP용 로컬 SLM
- **지식 복합**: Wiki 레이어가 추출 간 지식을 누적
- **시간적 추적**: 타임스탬프가 있는 엔티티 버전 기록
- **세션 범위**: 계층적 프로젝트/주제/세션 범위 지정
- **FTS5 퍼지 검색**: SQLite FTS5 BM25를 통한 순위 엔티티 검색
- **증분 추출**: SHA-256 콘텐츠 해시 추적
- **다중 도메인**: 코딩, 일상 생활, 법률 스키마
- **프로토콜 기반**: 확장 가능한 언어 지원을 위한 `LanguageExtractor` 프로토콜
- **프로덕션 준비 완료**: mypy strict, ruff clean, 860+ 테스트, 81%+ 커버리지
