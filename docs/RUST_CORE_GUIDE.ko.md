# Rust Core 확장 가이드

## Rust MCP 서버

신뢰하는 로컬 클라이언트에서 `mnemosyne-native mcp serve --db-path FILE`로 실행합니다. 경로를 생략하면 기본 그래프를 사용합니다. 세션당 기존 DB 하나를 열며 생성·이관은 하지 않습니다. 필요하면 `graph init` 또는 `graph migrate`를 먼저 실행하세요. 요청은 UTF-8 JSON-RPC 한 줄당 최대 8 MiB입니다.

`mnemosyne_` 접두사가 붙는 도구는 `search`, `query`, `get_entity`, `list_entities`, `stats`, `create_entity`, `update_entity`, `create_relation`, `add`, `update`, `extract`, `wiki_status`, `wiki_lint`, `wiki_rebuild`, `wiki_prune`, `ask`, `chat`입니다. 그래프 생성 시 기본 채널은 `mcp`이며 수정 시 범위와 채널을 유지합니다. requirement, decision, risk, conflict, blocker, release 생성·수정은 `auto_write: true`로 명시적으로 승인하지 않으면 저장하지 않고 `review_pending`을 반환합니다. 로컬 파일 읽기·외부 URL 요청·Wiki 발행이 가능하므로 신뢰하는 클라이언트만 연결하세요.

### 자연어 질의와 대화

```sh
mnemosyne-native ask "parse_config를 누가 호출하나요?" --db-path graph.db --project demo
mnemosyne-native chat "AuthService는 무엇인가요?" --db-path graph.db
mnemosyne-native chat "무엇을 호출하나요?" --session-id SESSION_ID --db-path graph.db
```

`ask`는 읽기 전용입니다. `chat`은 기존 DB에 질문과 답변을 함께 저장하고 `session_id`와 답변의 `turn_id`를 반환합니다. 이어서 대화할 때는 기존 `project`, `scope_id`, `source_channel`을 물려받습니다. 다른 범위를 지정하거나 보관한 세션을 재개하면 거부합니다. 최근 10개 발화를 사용하며 `MNEMOSYNE_CHAT_CONTEXT_TURNS`로 최대 100개까지 지정합니다. 알려진 인증정보 패턴을 가리고 발화당 16 KiB까지 저장합니다. DB를 보호하세요. 범위를 지정하면 범위 정보가 없는 장문 트리는 검색하지 않습니다.

모델이 없거나 실패하면 검색 근거를 직접 보여주며 `degraded: true`를 반환합니다. 자연어 답변을 생성하려면 `ask`, `chat`, `mcp serve`에 `--model-command PATH`를 지정하세요. 신뢰하는 실행 파일이 표준 입력에서 JSON 한 줄 `{system,question,context}`를 읽고 `{"answer":"... [entity:id]"}`를 출력해야 합니다. MCP 도구 인자로 실행 파일을 선택할 수 없습니다. 실제 검색된 개체·관계·발췌문 ID만 출처로 인정합니다.

또는 `MNEMOSYNE_LLM=local`(기본 `http://127.0.0.1:8080/v1`)이나 `MNEMOSYNE_LLM_BASE_URL`을 지정하면 curl로 OpenAI 호환 채팅 API를 호출합니다. 선택 설정은 `MNEMOSYNE_LLM_MODEL`, `MNEMOSYNE_LLM_API_KEY`, `MNEMOSYNE_LLM_MAX_TOKENS`, `MNEMOSYNE_LLM_TIMEOUT`(초)입니다. 질문·검색 근거·최근 대화가 전송되므로 신뢰하는 대상만 지정하세요. 다른 제공자로 자동 전환하거나 리디렉션을 따라가지 않습니다.

### 독립 수집 및 Wiki

```sh
mnemosyne-native ingest add ./notes --db-path graph.db --wiki-root ./wiki --dry-run
mnemosyne-native ingest add --text "TODO: 검토" --db-path graph.db --raw-root ./raw
mnemosyne-native ingest update ./raw --db-path graph.db --prune
mnemosyne-native ingest extract ./src --db-path graph.db --domain coding --incremental
mnemosyne-native wiki rebuild --db-path graph.db --wiki-root ./wiki
mnemosyne-native wiki doctor --db-path graph.db --wiki-root ./wiki
```

**생명주기 이력이 없는 초기화된 DB**를 사용하세요. `--dry-run`을 빼면 파일마다 커밋합니다. `update --stats`는 해시만 비교하며 `--prune`은 사라진 파일의 캐시만 지웁니다. 범위가 없는 장문에는 검색 가능한 요약 트리도 만듭니다. 공개 HTTP(S) 수집에는 curl과 UTF-8 본문이 필요합니다. URL 원본은 기본 `~/mnemosyne/raw`에, 인라인 원본은 `--raw-root` 지정 시에만 저장합니다. 원본에는 마스킹을 적용하지 않습니다. 수집 중 Wiki 발행은 `--wiki-root` 지정 시에만 수행하며 `--wiki-excerpts`로 마스킹한 발췌문을 포함합니다. 커밋 후 발행 실패 시 `wiki rebuild`로 재시도하세요. `wiki prune`은 `--apply-tombstones` 없이는 계획만 출력합니다.

기본 추출은 로컬 규칙(`daily`, `legal`, `coding`)과 Tree-sitter를 사용합니다. CLI 전용 `--model-command PATH`는 미리보기에서도 마스킹한 조각마다 신뢰하는 실행 파일을 호출합니다. 표준 입력으로 JSON `{domain,schema_hint,text}`를 받고 표준 출력으로 `{entities:[{id,type,name}],relations:[{source_id,target_id,relation_type}]}`를 반환해야 합니다. `MNEMOSYNE_LLM_TIMEOUT` 기본값은 300초입니다. 마스킹만으로 모든 비밀이 제거되지는 않습니다.

## 개요

`mnemosyne-core`의 기본 Cargo 라이브러리는 Python이나 CLI 파서 없이 내장 SQLite를 사용합니다. `mnemosyne_core::query`, `write`, `apply`, `ingest`, `project`, `scope`를 프로세스 안에서 호출할 수 있습니다. 그래프 쓰기와 이력 적용에는 DB 경로와 JSON 값을 넘기고, `Watch::run`은 콜백으로 JSON 한 줄씩을 전달합니다. 신뢰된 로컬 작업용이며 클라이언트 권한 검사를 대신하지 않습니다.

독립 실행 CLI는 `--features cli`로 빌드합니다. Python 어댑터는 내장 SQLite 대신 Python의 연결을 사용하므로 `--no-default-features --features host-sqlite`로 별도 빌드합니다(maturin 기본 설정).

일반 Wiki 인덱스는 `WIKI_INDEX_FORMAT = 1`인 코어에서 Rust로 렌더링합니다. Python이 대상 파일과 정렬, 기존 메모를 보존하는 쓰기를 담당합니다. 호환 코어가 없으면 Python이 렌더링합니다. 실제 렌더링 오류를 무시하고 다시 쓰지는 않습니다.

그래프·DB 함수는 신뢰된 로컬 호출자를 위한 저수준 API입니다. 범위 필터는 권한 검사가 아니며 `execute_query`는 임의 SQL을 실행하므로 에이전트 입력을 직접 전달하지 마세요. 운영 중인 지식 DB의 변경에는 기존 Python 생명주기 API를 사용합니다. [전환 기준](EXPERIENCE_GOVERNANCE_ROADMAP.ko.md)

`LIFECYCLE_FORMAT = 2`는 Rust가 그래프 쓰기와 생명주기 판단을 맡는다는 뜻입니다. `SQLITE_DRIVER_FORMAT = 1` 코어에서는 SQL 준비와 트랜잭션 실행도 `rusqlite`가 담당합니다. 휠은 SQLite 확장 API로 **같은 연결**을 사용합니다. 임시 트리거·권한 검사·WAL 잠금·백업·`:memory:` 데이터가 다른 연결로 분리되지 않습니다. 연결 생성·종료, 스키마 준비와 Wiki 발행은 Python에 남습니다.

`GRAPH_READ_FORMAT = 2`인 코어에서 `KnowledgeGraph`는 같은 연결로 개체·관계·이력 조회, FTS5·LIKE 검색, 범위 트리, 최단 경로와 그래프 통계를 처리합니다. Python은 질의 해석, 범위 ID 결정, 검색어 정규화, 응답 조립과 범위별 통계를 맡습니다. 구형·미설치 환경에서는 Python으로 읽습니다. 네이티브 오류를 Python으로 재시도하지 않으며 기존 FTS 실패 시 LIKE 검색은 유지합니다.

경로의 양 끝은 보이는 개체 ID를 우선하고, 없으면 이름이 같은 모든 개체를 후보로 삼습니다. 하나의 읽기 스냅샷에서 SQLite 인덱스로 출발점 ID와 관계 ID 순서에 따라 방향성 너비 우선 탐색을 합니다. 평행 관계는 보이는 관계 중 ID가 가장 작은 행의 이름을 사용합니다. 관계 수는 보이는 행 전체를 세고 밀도는 방향별 개체 쌍을 중복 없이 셉니다. 경로와 통계 조회에 NetworkX 캐시를 사용하거나 새로 만들지 않습니다. 비교하려면 각 휠을 별도 프로세스에서 `python scripts/bench/graph_reads.py`로 실행해 공개 API 시간과 결과 해시를 대조하세요.

투영 형식 1~3은 첫 투영 트랜잭션에서 추적 테이블·인덱스·트리거를 만들고 기존 데이터를 한 번 전체 투영합니다. 증분 투영은 영향받는 대상에 근거를 제공한 **모든 출처**를 다시 병합합니다. 현재 보이는 개체가 계속 보인다고 확인되면 그 개체에 연결됐다는 이유만으로 관계를 다시 처리하지 않습니다. 관계 자체가 바뀌거나 개체가 숨겨지거나 복원되면 다시 판정합니다. `replace` 입력은 부분 패치가 아니라 **한 출처의 전체 결과**입니다.

새 DB는 작업 키를 길이순으로 정렬하고 근거 인덱스를 작게 유지합니다. 일반 편집은 기존 테이블을 재구성하지 않습니다. 표준 구조를 이관하려면 점검 시간에 `mnemosyne-native graph migrate --db-path ./knowledge.db`를 실행하세요. 작업·근거 테이블을 재구성할 때는 쓰기 잠금을 유지하고 검증된 `pre-history` 백업에서 행을 읽어 기존 페이지를 재사용합니다. 백업·트랜잭션 로그·임시 정렬 공간이 필요하며 DB 파일 자체를 축소하지는 않습니다. 사용자 정의 인덱스나 뷰 등 의존 객체가 있으면 재구성을 건너뛸 수 있습니다. 인덱스만 변경하면 백업을 만들지 않습니다. 구형 실행 파일은 새 작업 구조에 쓸 수 없으므로 먼저 모든 쓰기 프로그램을 업데이트하세요. 과거 버전의 전체 토큰은 `lifecycle inspect`로 조회합니다.

투영 형식 2·3은 삭제분을 포함해 직접 영향받는 개체·관계 키 수가 관리 대상 수와 교체 전 그래프 행 수의 **각각 90% 이상**이면 전체 투영으로 전환합니다. 연결된 관계를 추가하기 전에 변경량에 비례하는 범위까지만 조회합니다. 90%는 보수적인 기준이며 모든 환경의 최적점은 아닙니다. 두 경로는 병합·이력 규칙을 공유합니다. 형식 1은 증분 방식입니다.

기본 설치와 독립 실행 파일에는 NetworkX가 필요 없습니다. Rust 휠이 없으면 Python이 동일한 최단 경로 선택 규칙을 적용하고 보이는 행만으로 약연결 요소를 계산합니다. 경험 회상은 공유 대상이 같은 기록 간 연결만 묶습니다. 빌드별로 새 프로세스에서 `python scripts/bench/networkx_dependency.py`를 실행하면 최초 경로 조회 시간·상주 메모리·반복 조회·협업 묶음 계산 비용을 비교할 수 있습니다. 두 빌드에 같은 Rust 휠을 설치하거나 양쪽 모두 휠 없이 비교하세요.

`kg.nx_graph`를 직접 사용할 때만 `networkx` 옵션이 필요합니다(소스에서 `pip install -e ".[networkx]"`). 첫 접근 시 범위 필터가 없는 그래프를 만듭니다. 접근 제어가 필요하면 범위를 지정해 조회 API를 사용하세요. 형식 3은 첫 요청 전까지 캐시용 변경분을 만들지 않습니다. `emit_delta`를 지정하지 않는 구형 호출자에게는 기존대로 변경분을 제공합니다. 캐시가 있으면 커밋 후 전체 갱신 표식 또는 변경분을 반영합니다. 알 수 없는 형식, 다른 연결의 커밋, 추적되지 않은 로컬 쓰기로 그래프가 교체될 수 있으므로 쓰기 후에는 `kg.nx_graph`를 다시 읽으세요.

옵션을 설치한 뒤 빌드별로 `python scripts/bench/networkx_cache.py`를 실행하면 새 프로세스의 시작 시간, 상주 메모리, 캐시를 요청하지 않은 상태의 반복 교체, 최초 접근 비용을 비교할 수 있습니다. 기존 투영·SQLite 드라이버 벤치마크도 이 옵션이 필요하며 캐시를 미리 만든 뒤 쓰기 시간을 잽니다.

네이티브 SQLite 휠마다 별도 프로세스에서 `python scripts/bench/projection.py`를 실행합니다. 초기화와 `observe`를 제외하고, 예열 후 `replace`부터 커밋·그래프 갱신까지 측정합니다. 사례 이름의 비율은 개체 수 기준입니다. 실제 경로(`path`)와 결과 해시, 시간을 함께 비교하세요.

`KnowledgeGraph`는 새 연결에 설치된 코어를 로드한 직후 확장 로딩을 다시 비활성화합니다. 저수준 함수를 직접 사용할 때는 새 `sqlite3.Connection`에 `cache = mnemosyne_core.install_sqlite_driver(conn)`을 먼저 호출하고 연결 종료 전에 `cache`를 해제합니다. 일반 앱에서는 기존 Python API를 사용하세요. Python에 확장 로딩 API가 없거나 생명주기 휠이 구형이면 그래프 쓰기는 Python으로 처리합니다. 로딩 오류나 쓰기 실패는 재시도하지 않습니다. 휠의 독립 SQL 함수도 확장 로딩 지원이 필요합니다.

성능 비교는 같은 장비에서 휠을 각각 설치하고 별도 프로세스로 `python scripts/bench/sqlite_driver.py`를 실행합니다. 임시 WAL DB와 메모리 DB에서 준비 3회 후 단건 갱신(10건 평균), 개체 100개·관계 99개 교체, 동일 작업 재전송을 각각 20회 측정합니다. 결과 단위는 마이크로초입니다. 비교 전에 `driver`와 `sqlite`를 확인하세요.

## 독립 그래프 CLI

`mnemosyne-native`는 SQLite를 내장하므로 Python 런타임이나 확장 휠이 필요 없습니다. 저장소 루트에서 안정판 Rust 툴체인과 C 컴파일러로 빌드합니다.

```sh
cargo build --manifest-path mnemosyne-core/Cargo.toml --locked --release --no-default-features --features cli --bin mnemosyne-native
mnemosyne-core/target/release/mnemosyne-native graph stats --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph query 'entity:task[*]@project:alpha' --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph search '예산' --db-path ./knowledge.db
mnemosyne-core/target/release/mnemosyne-native graph path 시작 끝 --db-path ./knowledge.db
```

릴리스 파일명은 `mnemosyne-native-<플랫폼>`이며 Windows는 `.exe`가 붙습니다. `--version`은 **코어 버전**입니다. 기존 설치 스크립트는 전체 앱을 설치합니다.

Evidence·경험 DB가 아닌 로컬 지식 그래프 DB를 지정하세요. 그래프 조회는 기존 DB를 읽기 전용으로 열고, FTS 색인이 없으면 LIKE로 검색합니다. 기본 경로는 `~/mnemosyne/graph/knowledge.db`이고 기존 앱과 같이 이전 경로도 확인합니다. 조회 한 건은 커밋된 WAL 변경을 포함해 같은 읽기 트랜잭션에서 처리합니다. SQLite가 WAL 보조 파일에 접근해야 할 수 있습니다.

`graph query`는 `entity:`, `relation:`, `path:`, `scope:`, `search:`를 지원합니다. `search:`는 개체 속성의 `line_start`, `line_end`와 처음 네 `evidence` 항목의 `revision`, `L10-L20` 같은 코드 줄 `locator`를 색인하지 않으며, 이전 색인은 `graph migrate`가 한 번 다시 만듭니다. 현재 프로젝트를 **지정한 DB**에서 찾으며 `--project 이름`으로 직접 지정하거나 `--global`로 자동 감지를 끕니다. `search`와 `path` 단축 명령은 자동 감지하지 않습니다. 통계는 전체 그래프 기준입니다. 필터는 권한 부여가 아닙니다. `@channel:work-slack`은 `slack_isolated`와 종료 코드 2를 반환하고, 잘못된 필터는 조회 범위를 넓히지 않고 실패합니다.

### 로컬 쓰기와 생명주기

쓰기와 생명주기 명령에는 반드시 `--db-path`를 지정하세요. `graph init`만 새 그래프를 만들며 기존 파일은 덮어쓰지 않습니다.

- `mnemosyne-native graph backup --db-path ./knowledge.db`는 WAL에 커밋된 내용까지 `knowledge.db.backup-<id>.bak`에 저장합니다. 조회에서 숨긴 데이터와 비공개 테이블까지 포함하므로 원본과 같은 수준으로 보호하세요.
- `mnemosyne-native graph migrate --db-path ./knowledge.db`는 생명주기 도입 전 그래프를 판별해 `knowledge.db.pre-lifecycle-<id>.bak`을 자동 생성합니다. 별도로 백업을 실행할 필요는 없습니다. 백업 검증부터 스키마 변경까지 다른 쓰기를 차단합니다. 스키마 변경이 실패하면 변경을 롤백하고 검증된 백업은 남깁니다. 이미 이관된 정상 DB는 `current`, `backup_path: null`을 반환하고 일부 생명주기 테이블·보호 트리거만 남은 DB는 거부합니다.
- 복구할 때는 `backup_path`의 파일을 **사용한 적 없는 새 경로**에 복사하세요. 실행 중인 DB를 덮어쓰거나 기존 WAL 파일과 섞지 마세요. 복사본을 당시 앱으로 열거나 다시 이관합니다. 전체 앱은 `GRAPH_MIGRATION_FORMAT = 1` 휠에서 같은 Rust 이관 코드를 쓰며 장문 문서·채팅·Slack 테이블은 별도로 초기화합니다. 휠이 없거나 구형이면 기존 Python 경로를 씁니다.

```sh
mnemosyne-native graph init --db-path ./new.db
echo '{"action":"create","kind":"entity","id":"a","type":"task","name":"계획"}' | mnemosyne-native graph write - --db-path ./new.db
mnemosyne-native lifecycle apply observe.json --db-path ./new.db
mnemosyne-native lifecycle apply extracted.json --db-path ./new.db --wiki-root ./wiki
mnemosyne-native lifecycle rebuild --db-path ./new.db --wiki-root ./wiki
mnemosyne-native lifecycle status --db-path ./new.db
mnemosyne-native lifecycle inspect source meeting:123 --db-path ./new.db
```

`graph write`는 UTF-8 JSON 파일 또는 표준 입력(`-`)으로 한 건을 받습니다. `action`은 `create` 또는 `update`이며 `kind`, `id`와 전체 `properties` 객체를 전달합니다. 생성 시 속성은 생략할 수 있습니다. 개체는 `type`, `name`이 필수이며 갱신 시 `source_content`와 `skip_if_unchanged: true`를 주면 같은 내용은 건너뜁니다. 관계 생성에는 `source_id`, `target_id`, `relation_type`이 필요하며 갱신 시 연결을 바꿀 수 없습니다. `scope_id`와 `source_channel`은 생성 시에만 지정합니다. 양 끝 개체가 같은 범위에 존재해야 합니다. 격리·삭제 표식·생명주기 관리 레코드는 직접 수정할 수 없습니다.

관리되는 근거는 `lifecycle apply 파일` 또는 `apply -`로 [기존 v1 요청](../README.md)인 `observe`, `replace`, `delete`, `approve`, `execute`를 처리합니다. 같은 `job_id`로 동일한 요청을 다시 보내도 중복 적용하지 않습니다. `inspect`는 철회된 근거도 포함하는 운영자용 이력입니다. `actor`는 인증 수단이 아니므로 신뢰된 로컬 환경에서만 사용하세요.

### 프로젝트와 스코프

```sh
mnemosyne-native project register . --name alpha --db-path ./knowledge.db
mnemosyne-native project show alpha --db-path ./knowledge.db
mnemosyne-native scope create topic Notes --parent-id "$PROJECT_SCOPE_ID" --db-path ./knowledge.db
mnemosyne-native scope create session Today --parent-id "$TOPIC_ID" --db-path ./knowledge.db
mnemosyne-native scope visible "$TOPIC_ID" --db-path ./knowledge.db
```

등록 결과의 `scope_id`를 프로젝트 ID로, 생성 결과의 `id`를 토픽 ID로 사용하세요. 두 명령 모두 `--metadata`에 JSON 객체를 받습니다. 디렉터리의 정규 경로를 해시해 프로젝트와 루트를 한 번에 등록하며 재시도해도 같은 ID를 반환합니다. `project list`와 `show [이름 또는 해시]`는 해당 스코프에 직접 속한 공개 개체만 집계합니다. 식별자를 생략하면 현재 프로젝트를 감지합니다. `project migrate`는 공개 개체가 있는 미등록 스코프를 등록하며 DB 스키마 이관과는 다릅니다. `project unregister 이름 또는 해시`는 스코프와 데이터를 보존합니다.

`scope create project 이름`은 미등록 루트를 만듭니다. 토픽의 부모는 프로젝트, 세션의 부모는 토픽 또는 세션이어야 합니다. `scope get ID`, `find 이름 [--scope-type 유형]`, `children`, `siblings`, `ancestors`, `descendants`, `visible`로 탐색합니다. `visible`은 전역 범위를 나타내는 `null`도 반환합니다. 독립 CLI는 `work-slack`을 제외합니다. **`scope delete ID`는 개체와 관계를 전역으로 옮겨 다른 프로젝트에서도 보일 수 있습니다.** 자식이 있으면 `--cascade`가 필요합니다. 하위 트리에 등록된 프로젝트, 생명주기 출처·관리 레코드 또는 격리 데이터가 있으면 전체 삭제를 거부합니다.

`KnowledgeGraph`는 `GRAPH_REGISTRY_FORMAT = 1` 휠에서 같은 Rust 코드를 쓰고, 구형 휠이나 미설치 환경에서는 Python을 사용합니다. `python scripts/bench/native_registry.py PACKAGED NATIVE`로 프로세스 시작 포함 시간과 내부 처리 시간을 나눠 비교합니다.

### 로컬 문서 색인

```bash
mnemosyne-native graph init --db-path ./documents.db
mnemosyne-native ingest index ./notes --exclude ./notes/private --db-path ./documents.db --dry-run
mnemosyne-native ingest index ./notes --exclude ./notes/private --db-path ./documents.db
mnemosyne-native graph search "출시" --db-path ./documents.db
```

**별도로 초기화한 최신 그래프**를 사용하세요. 첫 커밋부터 생명주기를 추적하므로 같은 DB에 버전 없는 `ingest add/update`를 실행할 수 없습니다. 절대 경로·제목·**본문**을 검색 근거로 저장하며 이전 버전은 이력과 백업에 남습니다. 분할 전에 알려진 인증정보 패턴을 가리지만 모든 비밀을 제거하지는 않습니다. DB와 발행한 Wiki를 보호하세요. 외부 모델 호출, 원본 파일 복사, 자동 Wiki 발행, 의미 기반 개체 추출은 하지 않습니다.

- UTF-8 `.md`, `.markdown`, `.txt` 파일 또는 디렉터리를 지정합니다. 점으로 시작하는 경로, 링크, 자동 생성 Wiki, `--exclude 경로`(반복 가능)는 건너뜁니다. Markdown은 ATX 제목, 텍스트는 단일 절을 기준으로 1,200자씩 나눠 `document → contains → section`으로 연결합니다. 파일당 50 MiB·5,000조각이 한도입니다.
- 기본값은 전역·`cli`입니다. `--scope-id ID`, `--source-channel 채널`은 같은 파일에서 바꿀 수 없고 Markdown 머리말에 단순 키로 명시한 값과 일치해야 합니다. 존재하지 않는 스코프와 `work-slack` 격리 범위는 거부합니다. 이 필터는 접근 제어가 아닙니다.
- `--dry-run`은 예상 건수만 반환합니다. 수정 시간이 아니라 SHA-256과 처리 규칙 버전을 비교합니다. `entities`·`relations`는 이번 교체 입력만 셉니다. 파일별로 커밋하므로 오류를 수정한 뒤 재실행하세요. 누락·이름 변경은 삭제로 간주하지 않습니다. Wiki 반영은 `lifecycle rebuild`로 별도 실행합니다.
- `mnemosyne ingest index`는 `GRAPH_DOCUMENT_FORMAT = 1` 휠이 있으면 같은 엔진을, 없으면 Python을 씁니다. 휠은 `ingest add/update`의 파일 탐색·스냅샷·분할과 긴 문서의 Markdown 분할에도 적용됩니다. `python scripts/bench/native_documents.py PACKAGED NATIVE`는 모델 호출 없이 동일한 색인 작업을 비교합니다. 해당 명령이 없는 구형 배포본에는 `-c`로 현재 Python 색인 코드를 실행합니다.

### 코드 색인

```bash
mnemosyne-native ingest extract ./src
mnemosyne-native graph init --db-path ./code.db
mnemosyne-native ingest index ./src --code --exclude ./src/vendor --db-path ./code.db --dry-run
mnemosyne-native ingest index ./src --code --exclude ./src/vendor --db-path ./code.db
mnemosyne-native graph query 'relation:calls' --db-path ./code.db
```

`ingest extract`는 DB 없이 선언을 JSON으로 출력합니다. 시그니처·기본값·문서 문자열을 포함할 수 있으므로 원본처럼 보호하세요. `--code`는 텍스트 대신 `.py`, `.js`, `.jsx`, `.ts`, `.tsx`, `.go`, `.rs`만 색인합니다. 디렉터리 순회에서 점 경로, 링크, `node_modules`, `target`, `venv`, `__pycache__`는 제외합니다. 소스 실행이나 모델 호출은 없습니다. 독립 추출과 색인은 파일당 UTF-8 2 MiB까지 지원합니다. 문법 오류 또는 선언·가져오기·호출 합계 5,000개 초과 시 해당 파일을 교체하지 않고 이전 버전을 유지하며, 그 파일은 `skipped_files`에 보고하고 나머지 파일은 계속 색인합니다. 프로젝트 그래프는 2 MiB 초과 파일도 같은 방식으로 건너뛰고, 처음 보는 파일은 그래프에 넣지 않습니다. 파싱 실패는 내용 해시로 `lifecycle_project_skipped`에 기억해 같은 내용을 다시 파싱하지 않으며, 파일이 바뀌거나 `--full-scan`을 쓰거나 릴리스에서 파서가 바뀌면 다시 시도합니다. 내장 문법이 잘못 읽는 `f<typeof import("m")>()` 같은 TypeScript import 타입은 import를 가린 채 파싱하며 import로 기록하지 않습니다. 파일별 커밋·스코프·이력·백업 규칙은 문서 색인과 같습니다.

그래프에는 경로·식별자·의존성 이름·행 번호를 저장하며 본문·문서 문자열·인자 값은 저장하지 않습니다. `module`이 `defines`와 `imports`의 출발점입니다. `calls`는 같은 파일에서 이름이 유일한 일반 함수를 우선 연결하고, 판단할 수 없으면 `call_target` 참조를 남깁니다. 정적 구문 관계로, 실행 시 호출이나 파일 간 연결을 확정하지 않습니다. 서로 다른 파일의 동명 심벌은 합치지 않습니다.

`GRAPH_CODE_FORMAT = 1` 휠에서 `TreeSitterExtractor`, 코딩 파이프라인, `mnemosyne ingest extract`는 Rust 문법을 사용합니다. 기존 추출 결과는 호환 형식을 유지하며 `--code`에서 메서드와 의존성까지 색인합니다. 휠이 없으면 기존 추출 API는 Python 바인딩 또는 제한적인 정규식 경로를 사용합니다. **코드 색인에는 새 휠이나 독립 CLI가 필요합니다.** `python scripts/bench/native_code.py NATIVE`로 캐시 없는 추출과 프로세스 시작 포함 시간을 나누어 비교합니다.

### 프로젝트 의존성 그래프

```bash
mnemosyne-native graph init --db-path ./project.db
mnemosyne-native project register ./repo --name demo --db-path ./project.db
mnemosyne-native ingest index ./repo --code --project-graph --db-path ./project.db --dry-run
mnemosyne-native ingest index ./repo --code --project-graph --db-path ./project.db
mnemosyne-native graph query 'relation:depends_on' --project demo --db-path ./project.db
```

등록한 루트 전체가 한 출처입니다. 스코프는 등록에서 결정하며, 다른 스코프를 지정하거나 같은 스코프에서 파일별 `--code` 색인과 섞을 수 없습니다. 별도로 등록한 하위 프로젝트는 제외합니다. 앱 CLI와 `index_documents(..., code=True, project_graph=True)`에는 `GRAPH_PROJECT_CODE_FORMAT = 1` 휠이 필요합니다.

`depends_on`은 사용하는 파일에서 제공 파일로, `imports_symbol`은 모듈에서 가져온 선언으로, `calls`는 호출자에서 대상으로 향합니다. 모듈 이름은 루트 기준 경로입니다. Python 패키지·상대 import, JS/TS 상대 경로의 ES 모듈, Go 동일 패키지·루트 `go.mod` 모듈, Rust의 파일 모듈 선언 및 `use` 등 정적으로 판별 가능한 연결만 만듭니다. 이름만 같은 다른 파일로 추측하지 않습니다. 외부 패키지·모호한 대상·동적 호출은 미해결 참조로 남을 수 있습니다. 컴파일러의 타입 해석이나 실행 추적이 아닙니다.

**완전한 재검색에 성공하면 삭제되거나 `--exclude`로 빠진 파일도 현재 그래프에서 사라집니다.** 파싱·저장에 실패하면 이전 버전과 캐시를 함께 유지합니다. 변경 시에는 공개 심벌과 모듈 경로를 비교하고 이전에 찾지 못한 import나 모호했던 후보도 다시 확인합니다. 파일 추가·삭제, Rust 모듈이나 Go 패키지 변경 시 해당 언어의 구조를 모두 읽을 수 있습니다.

매 실행마다 파일 목록과 메타데이터는 전체 대조합니다. 파일 식별자·크기·수정 시각·변경 시각이 모두 같으면 저장한 해시를 재사용합니다. 변경 시각을 얻을 수 없거나 정밀도가 낮으면 다시 읽습니다. 메타데이터만 바뀐 파일은 그래프 버전을 올리지 않고 캐시만 갱신합니다. 기존 인라인 캐시는 첫 저장 때 파일별로 분리합니다. `--dry-run`은 어느 쪽에도 쓰지 않습니다.

- `--changed src/main.py`를 반복하면 감시기 등이 알려 준 루트 기준 상대 경로를 강제로 해시합니다. 절대 경로와 `..`는 허용하지 않습니다.
- `--git-changes`는 등록 루트가 Git 작업 트리의 최상위일 때 스테이징·미스테이징·미추적 경로를 추가로 확인합니다. Git이 없거나 조회에 실패하면 중단합니다. 두 옵션 모두 목록을 좁히지 않으므로 누락·되돌리기·삭제도 감지합니다. `.gitignore`는 색인 제외 규칙이 아닙니다.
- `--full-scan`은 모든 코드 파일의 해시를 다시 계산합니다. 메타데이터가 보존되거나 갱신이 지연되는 파일 시스템에서 사용하세요. 내용이 같은 파일을 다시 파싱하는 옵션은 아닙니다.
- 같은 Python 그래프 연결이나 감시기에서 최대 32개 파일의 구문 트리를 재사용합니다. 최초 색인 시 32~256 KiB 파일 중 캐시의 빈 공간에 들어가는 가장 큰 파일 하나만 보관하며, 최근 편집한 파일보다 먼저 내보냅니다. 더 큰 파일을 편집하면 원문을 압축해 보관할 수 있습니다. 저장한 원문은 파일당 256 KiB, 합계 512 KiB까지, 구문 노드는 합계 65,536개까지 보관합니다. 파싱·압축 해제에 쓰는 임시 메모리는 별도입니다. 한도를 넘는 파일도 캐시 없이 파싱합니다. Python 파일을 반복 편집할 때 편집 지점 앞에서 완전히 끝난 최상위 구문이 32 KiB 이상이고 원문과 구문 구조가 모두 같으면 해당 부분의 추출 결과도 재사용할 수 있습니다. 이후 편집 지점과 이 구간 사이에 32 KiB 이상의 구문이 있으면 재사용 구간을 편집 지점으로 옮깁니다. 구문 노드가 한도를 넘는 Python 파일은 원문과 재사용 구간만 보관합니다. 다음 편집에서는 나머지 원문이 0열에서 시작하고 `else:`처럼 앞 구문에 이어질 수 없을 때만 재사용 구간 뒤의 구문을 파싱합니다. 그렇지 않으면 파일 전체를 파싱합니다. 보관한 추출 결과는 구문 노드 한도에 포함합니다. 원문과 트리는 SQLite에 저장하지 않습니다.
- 전체 검사에서 변경이 없으면 감시기는 검증된 원문 하나를 보관합니다. 256 KiB 초과 1 MiB 이하 중 가장 큰 파일은 일치하는 트리가 있거나 이전 압축 파싱 결과가 32 KiB 미만이고 원문도 압축 후 한도에 들어가면 우선합니다. 그렇지 않으면 32~256 KiB 중 조건에 맞는 가장 큰 파일을 씁니다. 감시기는 시작 직후 별도 스레드에서 이 파일의 구문 트리를 준비하며, 같은 Python 연결에 일치하는 트리가 있으면 재사용합니다. 첫 알림이 이 파일 하나에만 해당하면 디바운스 대기 중에 이 트리를 기다립니다. 커밋 전에는 실제 파일을 다시 읽고 검증합니다.
- 검증된 Python 구문 트리를 재사용할 때는 같은 스레드에서 앞부분의 완결된 구문도 메모리에서 미리 분석합니다. 해당 부분의 원문이나 구문 구조가 바뀌면 이 결과를 쓰지 않습니다. 편집기의 원자적 파일 교체를 방해하지 않도록 대기 중에는 실제 파일을 미리 열지 않습니다.
- 대기가 끝나고 경로 검사를 통과한 기존 파일 하나가 192 KiB 이상이면, 감시기는 메모리에 없는 이전 파싱 결과의 저장 크기를 확인합니다. 압축된 결과가 32 KiB 이상이거나 비압축 JSON이 512 KiB 이상일 때만 검증과 파일 읽기를 겹치려고 별도 스레드를 시작합니다. 주석이 많아도 파싱 결과가 작으면 추가 스레드를 쓰지 않습니다. 내용이 그대로면 검증 결과를 버리고, 변경됐는데 이전 결과가 손상됐으면 전체를 다시 색인합니다.
- 페이지가 4 KiB 이하인 WAL DB에서 프로젝트 변경분을 커밋할 때는 기본 체크포인트 간격을 1,000페이지에서 4,096페이지로 잠시 늘립니다. SQLite 3.51 이상에서 WAL이 3,840프레임 이상이고 아직 DB에 반영한 프레임이 없으면, 감시기는 커밋 결과를 알린 뒤 유휴 시간에 `PASSIVE` 체크포인트를 시도합니다. 연속 편집 중에는 4,096프레임까지 미룰 수 있으며 이때 자동 체크포인트 간격은 일시적으로 4,352페이지가 됩니다. 체크포인트가 다음 편집 처리까지 남은 시간의 1배 이상 2배 미만 걸리면 다음에는 3,328프레임 이후부터 반영할 수 있습니다. 남은 시간의 1/4을 넘게 남기고 끝나거나 유휴 상태가 되면 기존 기준으로 돌아갑니다. 소요 시간이 2배 이상일 때도 느린 동기화를 더 자주 반복하지 않도록 기존 기준을 씁니다. 이미 대기가 끝난 편집은 먼저 처리하고 파싱과 체크포인트를 병행합니다. 변경이 없거나 `--dry-run`이면 새로 예약하지 않습니다. 읽기 작업이 반영을 지연시킬 수 있어 이 기준은 크기 상한이 아닙니다. 0을 포함한 다른 간격 설정과 커밋 내구성은 바꾸지 않습니다.
- 대규모 최초·전체 검사에서는 최대 8개 작업자가 파일을 병렬로 읽고 파싱합니다. 오류는 파일 탐색 순서대로 보고하고 SQLite 쓰기는 한 연결에서 순차 처리합니다. 빈 그래프에 처음 대량으로 저장할 때는 커밋 전에 FTS5 검색 인덱스를 병합해 후속 편집 때 초기 병합 비용이 몰리지 않도록 합니다.
- Python에서는 `GRAPH_PROJECT_CACHE_FORMAT = 1` 휠과 `changed_paths=[...]`, `git_changes=True`, `full_scan=True`를 사용합니다.
- `hashed_files`는 첫 검사에서 해시한 코드 파일 수입니다. 루트 `go.mod`와 커밋 전 재확인은 제외합니다. `cache_reads`는 DB에서 읽어 해석한 구조 수, `cache_writes`는 내용 변경이나 재구축으로 저장할 파일 행 수입니다. 시각만 갱신하거나 삭제하는 행은 제외합니다. `fact_writes`는 그중 파싱 결과까지 저장할 행 수입니다.

- `affected`: 변경·삭제 파일과 이전 및 새 의존성을 역방향으로 따라간 직접·간접 영향 범위입니다.
- `parsed_files` / `relinked_files`: 재파싱한 파일 수와 새 그래프에서 실제로 다시 연결한 파일 수입니다. 간접 영향 파일까지 모두 다시 연결하지는 않습니다.
- `entities` / `relations` / `retired`: 새로 기록한 개체·관계 근거와 비활성화한 이전 근거 수입니다. `--dry-run`은 예상 수만 반환합니다. `dependencies`와 `cross_file_calls`는 전체 프로젝트 기준입니다.

구조가 같으면 소스 버전만 올라가고 해당 근거의 `revision`은 마지막 변경 버전으로 유지됩니다. `lifecycle inspect`의 버전 토큰에 `retired`가 있으면 해당 키를 제외한 뒤 그 버전의 새 근거를 더합니다. 없으면 전체 교체입니다. 현재 근거는 최신 버전 번호 대신 `active=1`로 구분합니다. 첫 증분 커밋 때 투영 추적이 자동 전환되며, 일반 외부 `replace`는 여전히 완전한 근거 집합을 요구합니다.

`python scripts/bench/native_project_graph.py PREVIOUS_EXE NEW_EXE`는 이전 파일 색인과 새 프로젝트 색인의 최초 실행·무변경·제공자 변경 시간을 비교합니다. 이전 경로에는 파일 간 해석이 없으므로 동일 기능의 언어별 속도 비교는 아닙니다.

`python scripts/bench/native_project_incremental.py PREVIOUS_EXE NEW_EXE`는 양쪽 모두 프로젝트 모드로 실행합니다. 규모별 최초 실행·무변경·본문 수정·공개 함수 이름 변경 시간과 DB 증가량을 비교하고, 전체 재구축 결과와 기존 실행 파일을 교대로 사용한 결과를 대조합니다.

`python scripts/bench/native_project_cache.py PREVIOUS_EXE NEW_EXE`는 직전 증분 투영 버전과 파일별 캐시 버전의 실행 시간·최대 상주 메모리·DB 크기를 비교합니다. 무변경 전체 해시 검사도 별도로 측정하고, 현재 그래프와 활성 근거를 대조합니다.

### 상주 감시

```sh
mnemosyne-native ingest watch ./repo --db-path ./project.db --exclude ./repo/vendor
```

등록한 루트에서 실행하고 Ctrl-C로 종료합니다. `mnemosyne ingest watch`는 `GRAPH_PROJECT_WATCH_FORMAT = 1` 휠에서 같은 Rust 감시기를 사용합니다. `ingest index --code --project-graph`와 동일한 `--exclude`와 `--source-channel`을 사용하세요. 감시는 DB에 쓰므로 먼저 일회성 색인의 `--dry-run`으로 범위를 확인하세요.

감시를 시작한 뒤 전체 파일을 해시합니다. 연속 저장은 `--debounce-ms`(기본 25, 범위 1–5000) 동안 모아 알림에 포함된 경로만 다시 확인합니다. 파일 이름 변경은 확인 가능한 양쪽 경로를 반영합니다. 디렉터리 이동·불명확한 알림·버퍼 초과·외부 DB 쓰기·재시작 시에는 전체를 대조합니다. 알림 없이 누락된 변경도 `--reconcile-secs`(기본 300, 범위 1–86400)마다 전체 내용을 검사해 복구합니다. 모든 중간 저장을 기록하는 방식은 아니며, 누락된 변경은 다음 대조까지 보이지 않을 수 있습니다. 감시 루트 자체를 이동·교체했다면 다시 시작하세요.

표준 출력은 줄마다 JSON 한 건입니다. 최초 색인이 끝나면 `ready`를 출력하고 시작 실패 시 종료합니다. 이후 `indexed`에는 `mode`(`paths` 또는 `full`), 사유 `reason`, 통계 `stats`, 병합 대기를 뺀 처리 시간 `index_ms`가 담깁니다. 갱신 실패 시 `error`와 원인을 출력하고 이전 그래프를 유지하며 다음 알림이나 주기 검사에서 전체를 재시도합니다. 파싱할 수 없는 파일은 갱신 실패가 아니며 `stats.skipped_files`에 보고합니다. `python scripts/bench/native_project_watch.py NATIVE`는 독립 CLI와 상주 감시의 저장부터 응답까지 걸린 시간을 비교하고 활성 근거를 대조합니다.

감시기마다 프로젝트 파일 해시, 의존 관계와 역의존성 인덱스를 메모리에 유지합니다. 최근 사용한 파일 구조는 최대 256개까지 보관하며, 한 번에 한도를 넘는 구조는 보관하지 않습니다. `stats.graph_cache_hit`는 직전 그래프 재사용 여부, `cache_hits`는 메모리에서 꺼낸 파일 구조 수, `cache_reads`는 DB에서 읽어 해석한 구조 수입니다. 같은 내용을 다시 저장하면 그래프는 재사용해도 두 파일 구조 카운터는 모두 0일 수 있습니다.

외부 쓰기·실패·알림 유실·정기 대조·재시작 시 SQLite에서 체크포인트를 다시 읽습니다. 큰 파싱 결과는 파일 해시·시각·의존 대상과 분리합니다. 기존 파일의 큰 구조는 다시 열 때가 아니라 다음 내용 변경 시 옮깁니다. 구조가 그대로라면 이 이동은 `fact_writes`에 포함하지 않습니다. 큰 구조는 저장 시 압축할 수 있습니다. 구버전으로 분리되거나 압축된 구조를 읽으면 캐시를 재구축할 수 있습니다. 출처 행에는 전체 그래프 대신 요약만 남깁니다. 로드할 때 프로젝트 해시와 의존 관계 검증값을, 구조를 사용할 때는 압축 전 데이터의 검증값을 대조합니다. 데이터가 누락되거나 압축 해제 또는 검증에 실패하면 원본에서 재구축합니다. 대량 색인 시 SQLite 기본 페이지 캐시를 일시적으로 최대 128MiB까지 늘리며 별도 지정한 크기는 변경하지 않습니다.

v2·v3 체크포인트는 프로젝트 변경을 처음 확정할 때 그래프와 같은 트랜잭션에서 v4로 전환합니다. 미리보기나 내용이 같은 재검사에서는 전환하지 않습니다. v2는 의존 대상도 채웁니다. 출처 ID와 기존 근거 이력은 유지하지만 프로젝트 `content_hash`와 `source_version`은 계산 방식이 달라지므로 같은 추출기 버전끼리 비교하세요.

v4는 경로순으로 파일 32개씩 묶어 SHA-256 트리를 만듭니다. 감시 중 경로 집합이 같으면 변경된 묶음과 그 상위 해시만 다시 계산합니다. Go 모듈은 루트 해시에 반영합니다. 경로 추가·삭제·이름 변경이나 체크포인트 재로딩 때는 트리 전체를 만듭니다. `stats.manifest_hashed_files`는 파일 본문이 아니라 이전 체크포인트 검증과 새 프로젝트 해시 계산에 사용한 파일 항목 수의 합입니다. 의존 관계가 바뀌면 별도로 전체 연결의 검증값을 다시 계산합니다.

파싱 결과와 심벌 연결 정보가 그대로인 파일은 해시와 변경 시각만 갱신합니다. 본문만 달라진 경우에도 영향 범위와 새 버전은 기록하되 재연결과 구조 저장은 생략합니다. 기존 미처리 그래프 갱신은 여전히 실행합니다.

`python scripts/bench/native_project_resident.py PREVIOUS_EXE NEW_EXE`는 같은 v2·v3·v4 DB의 사본에서 시작해 초기 실행·첫 변경·첫 투영과 이후 반복 저장을 구분합니다. 처리 시간, 저장부터 응답까지의 지연, 상주 메모리, 해시 계산 범위, 구조 저장 수, 체크포인트 크기와 WAL 증가량·프레임 수를 비교합니다. 버전별 해시를 독립적으로 다시 계산하고 매번 그래프·활성 근거·영향 범위를 대조합니다. 이전 버전의 해시 항목 수와 구조 저장 수는 기존 동작으로부터 추산합니다. 별도 읽기 연결로 WAL 재사용을 막습니다. Windows에서는 감시기 쓰기 전송량(표준 출력 포함)과 마지막 WAL 체크포인트의 쓰기 전송량도 따로 측정합니다. 운영체제 전송량과 WAL 크기는 저장 장치 내부의 실제 쓰기량이 아닙니다.

### 생명주기 Wiki

DB마다 별도 `--wiki-root`를 지정하세요. `lifecycle rebuild`는 원본을 다시 읽지 않고 현재 공개 가능한 그래프에서 `index.md`를 생성·교체합니다. 처음 실행하면 세대 추적을 시작합니다. 구형 인덱스와 생성 표시가 있는 출처·개체 문서는 `.lifecycle-history`에 보관하며, 표시 없는 개별 문서는 그대로 둡니다. 스냅샷에 DB 실제 경로의 해시와 세대를 기록하고 교체 직전에 세대를 다시 확인합니다. 기존 다중 페이지 `wiki rebuild`와는 다른 명령입니다.

`apply --wiki-root`는 **그래프 커밋 후** 발행합니다. 발행 실패 시 종료 코드 1과 함께 표준 출력에 `graph_committed: true`, `wiki_dirty: true`, `wiki_error`를 반환합니다. 그래프를 직접 조회하고 **`lifecycle rebuild`만** 재시도하세요. 성공 시 바깥 필드는 커밋 시점, `wiki`는 발행 시점의 상태입니다. 전체 앱은 호환 휠(`LIFECYCLE_WIKI_FORMAT = 1`)에서 같은 Rust 렌더러를 쓰며 발행은 Python이 맡습니다. 휠이 없거나 구형일 때만 Python으로 렌더링합니다.

`python scripts/smoke_native.py NATIVE`로 동등성을 확인합니다. 조회는 `python scripts/bench/native_cli.py PACKAGED NATIVE`, 쓰기는 `scripts/bench/native_write.py`, Wiki 발행은 `scripts/bench/native_wiki.py`에 같은 인수를 줍니다. Wiki 비교는 파일 바이트를 대조하고 프로세스 시작을 포함한 시간과 같은 프로세스 안의 재구축 시간을 분리해 측정합니다. `python scripts/bench/native_migration.py PACKAGED NATIVE`는 임시 복사본으로 백업·이관·재실행을 비교하고 무결성·저장된 행·그래프 스키마·검색 결과를 검증합니다.

## 설치 방법

**참고**: Rust 코어는 현재 **별도의 선택적 확장**으로 제공되며, 메인 `mnemosyne-kg` 패키지와 독립적으로 설치해야 합니다. 메인 패키지 설치 시 자동으로 빌드되지 않습니다.

### 방법 1: GitHub Releases에서 설치 (권장)

일반적인 플랫폼에 대해 GitHub Releases에서 미리 빌드된 휠을 사용할 수 있습니다:

```bash
# GitHub Releases에서 플랫폼별 휠 다운로드
# https://github.com/tipsy-kereru/mnemosyne/releases

pip install mnemosyne_core-*.whl
```

지원되는 플랫폼:
- `linux-x86_64` (manylinux2014)
- `darwin-arm64` (macOS Apple Silicon)
- `darwin-x86_64` (macOS Intel, 최선 노력)

### 방법 2: 소스에서 빌드

기여자나 지원되지 않는 플랫폼의 경우:

```bash
# 저장소 복제
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne/mnemosyne-core

# Rust 툴체인 설치 (일회 설정)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source $HOME/.cargo/env

# maturin 설치
pip install maturin

# 빌드 및 설치
maturin develop --release  # 개발용
# 또는
maturin build --release && pip install target/wheels/mnemosyne_core-*.whl  # 휠용
```

### 방법 2: 미리 빌드된 휠

일반적인 플랫폼에 대해 GitHub Releases에서 미리 빌드된 휠을 사용할 수 있습니다:

```bash
# GitHub Releases에서 플랫폼별 휠 다운로드
# https://github.com/tipsy-kereru/mnemosyne/releases

pip install mnemosyne_core-*.whl
```

지원되는 플랫폼:
- `linux-x86_64` (manylinux2014)
- `darwin-arm64` (macOS Apple Silicon)
- `darwin-x86_64` (macOS Intel, 최선 노력)

### 방법 3: 소스에서 빌드

기여자나 지원되지 않는 플랫폼의 경우:

```bash
# 저장소 복제
git clone https://github.com/tipsy-kereru/mnemosyne.git
cd mnemosyne/mnemosyne-core

# 릴리즈 휠 빌드
maturin build --release

# 로컬 설치
pip install target/wheels/mnemosyne_core-*.whl
```

## 요구 사항

### 시스템 요구 사항

- **Rust**: 1.70+ (rustup 또는 시스템 패키지 관리자 통해)
- **Python**: 3.11+ (3.13 권장)
- **maturin**: 0.15+ (소스에서 빌드 시)

### 플랫폼 지원

| 플랫폼 | 상태 | 참고 |
|----------|--------|-------|
| Linux x86_64 | ✅ 전체 | 미리 빌드된 휠 제공 |
| Linux aarch64 | ⚠️ 최선 노력 | 소스에서 빌드 |
| macOS ARM64 | ✅ 전체 | 미리 빌드된 휠 제공 |
| macOS x86_64 | ⚠️ 최선 노력 | 소스에서 빌드 |
| Windows x86_64 | 지원 | CPython 3.11용 코어를 릴리스 EXE에 포함 |

## 검증

Rust 코어가 작동하는지 테스트하세요:

```python
# test_rust_core.py
import mnemosyne_core

# Wiki 모듈 테스트
markdown_files = mnemosyne_core.glob_markdown(".", False)
print(f"발견된 마크다운 파일: {len(markdown_files)}개")

# Graph 모듈 테스트
query = mnemosyne_core.EntityQuery(limit=10)
print(f"쿼리 생성됨: {query}")

# Database 모듈 테스트
print("Rust 코어 모듈이 성공적으로 로드되었습니다!")
```

테스트 실행:
```bash
pip install pytest
pytest tests/test_rust_core_*.py -v
```

## 모듈 API

### Wiki 모듈

```python
import mnemosyne_core

# 마크다운 파일 찾기
root = "/path/to/wiki"
entities = sorted(mnemosyne_core.glob_markdown(root + "/entities", True))
sources = sorted(mnemosyne_core.glob_markdown(root + "/sources", True))
options = mnemosyne_core.IndexOptions("2026-01-01T00:00:00Z", ["## Editing guidance"], False)
index_text = mnemosyne_core.rebuild_index(root, entities, sources, options)
```

### Graph 모듈

Evidence·경험·프로젝트 뷰의 권한은 호출자가 보낸 `scope_id`가 아니라 제공자의 현재 설정으로 판정합니다.
아래 로컬 API의 범위 필터는 탐색·집계 전에 관계와 양쪽 개체에 적용됩니다. 생략하면 여러 범위를 조회합니다.
출발점이나 도착점이 보이지 않으면 `ValueError`, 두 개체가 보이지만 경로가 없으면 `None`입니다.

```python
import mnemosyne_core

# 엔티티 쿼리
query = mnemosyne_core.EntityQuery(
    search_term="authenticate",
    entity_type="function",
    scope_id="project-x",
    limit=100
)
results = mnemosyne_core.query_entities("/path/to/graph.db", query)

# 관계 쿼리
rel_query = mnemosyne_core.RelationQuery(
    source="e1",
    relation="calls",
    scope_id="project-x",
    limit=100
)
relations = mnemosyne_core.query_relations("/path/to/graph.db", rel_query)

# 최단 경로 찾기
path = mnemosyne_core.find_path("/path/to/graph.db", "EntityA", "EntityB", scope_id="project-x")
if path is not None:
    print(f"경로 길이: {path.length}")

# 통계 가져오기
stats = mnemosyne_core.get_stats("/path/to/graph.db", scope_id="project-x")
print(f"엔티티: {stats.entity_count}, 관계: {stats.relation_count}")
```

### Database 모듈

```python
import mnemosyne_core

# 원시 SQL 쿼리 실행
result = mnemosyne_core.execute_query(
    "/path/to/db.db",
    "SELECT * FROM entities WHERE type = ?",
    ["function"]
)
print(f"발견된 행: {result.row_count}개")

# 엔티티 대량 삽입
entities = [
    mnemosyne_core.EntityInsert(
        id="e1",
        entity_type="function",
        name="authenticateUser",
        properties="{}",
        created_at="2024-01-01T00:00:00Z",
        updated_at="2024-01-01T00:00:00Z",
        version=1,
        source_channel="rust"
    )
]
batch_result = mnemosyne_core.batch_insert_entities("/path/to/db.db", entities)
print(f"삽입됨: {batch_result.inserted}")

# 엔티티 대량 업데이트 (skip-unchanged 최적화 포함)
updates = [
    mnemosyne_core.EntityUpdate(
        id="e1",
        entity_type="function",
        name="authenticateUser",
        properties='{"verified": true}',
        updated_at="2024-01-02T00:00:00Z",
        content_hash="new-hash"
    )
]
# 저장된 해시와 일치하면 업데이트가 건너뜀
batch_result = mnemosyne_core.batch_update_entities(
    "/path/to/db.db",
    updates,
    skip_unchanged=True
)
```

## 문제 해결

### Rust 컴파일러를 찾을 수 없음

**오류**: `cargo: command not found`

**해결책**: Rust 툴체인 설치:
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

### macOS에서 빌드 실패

**오류**: `ld: library not found for -lssl`

**해결책**: Homebrew를 통해 OpenSSL 설치:
```bash
brew install openssl
export OPENSSL_DIR=$(brew --prefix openssl)
```

### Python 버전 호환되지 않음

**오류**: `Python 3.10 is not supported`

**해결책**: Python 3.11+로 업그레이드:
```bash
# macOS
brew install python@3.13

# Linux
sudo apt install python3.13  # Ubuntu/Debian
sudo dnf install python3.13  # Fedora
```

### maturin을 찾을 수 없음

**오류**: `maturin: command not found`

**해결책**: maturin 설치:
```bash
pip install maturin
```

## 개발

### 릴리즈용 빌드

```bash
cd mnemosyne-core
maturin build --release --strip
```

### 디버그용 빌드

```bash
cd mnemosyne-core
maturin build
```

### 테스트 실행

```bash
# Rust 단위 테스트
cargo test --lib

# Python 통합 테스트
pytest tests/test_rust_core_*.py -v
```

### 새 함수 추가

1. 적절한 모듈에 함수 추가 (`src/wiki.rs`, `src/graph.rs`, 또는 `src/db.rs`)
2. `#[pyfunction]`으로 표시
3. `src/lib.rs` 모듈 내보내기에 추가
4. `src/lib.rs`에서 Python 바인딩 추가
5. 빌드 및 테스트

## 성능 벤치마크

테스트 제트 결과 기준 (45개 테스트, 총 0.06초):

| 작업 | Python | Rust | 속도 향상 |
|-----------|--------|------|---------|
| Wiki 재빌드 (500 파일) | 5초 | 1-2초 | 2.5-5배 |
| Graph 쿼리 (1만 엔티티) | 500ms | 100-200ms | 2.5-5배 |
| 대량 삽입 (100 엔티티) | 30ms | 10ms | 3배 |
| FTS5 검색 | 가변 | 2-3배 더 빠름 | C에서 BM25 |

## 아키텍처

```
mnemosyne-core/
├── src/
│   ├── lib.rs          # Python 모듈 정의
│   ├── wiki.rs         # Wiki 작업 (glob, index, write)
│   ├── graph.rs        # Graph 쿼리 (search, path, stats)
│   ├── db.rs           # Database 작업 (query, batch)
│   └── types.rs        # 공유 타입 (EntityQuery, BatchResult 등)
├── Cargo.toml          # Rust 의존성
└── tests/              # Rust 단위 테스트
```

**의존성**:
- `pyo3`: Python 바인딩
- `rusqlite`: SQLite 인터페이스
- `petgraph`: 그래프 알고리즘
- `rayon`: 병렬 처리
- `serde`: 직렬화
- `chrono`: 날짜/시간 처리

## 기여

Rust 코어에 기여할 때:

1. Rust 모범 사례 따르기 (`cargo clippy -- -D warnings`)
2. 새 함수에 테스트 추가
3. 이 문서 업데이트
4. 제출 전 전체 테스트 제트 실행
5. Python 바인딩이 제대로 입력되었는지 확인

## 라이선스

메인 Mnemosyne 프로젝트와 동일 (MIT/Apache-2.0 하이브리드 - LICENSE 파일 참조).

## 관련 문서

- [메인 README](../README.md)
- [바이너리 설치 가이드](BINARY_INSTALL.md)
- [아키텍처](ARCHITECTURE.md)
- [Python 매뉴얼](MANUAL.md)
