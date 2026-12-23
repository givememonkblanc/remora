# Fin과 Manta에서 Remora 경유하기

## 로컬 사용자 서비스

이 작업 환경의 기본 경로는 Manta CLI(native) → Remora(`127.0.0.1:8343/v1`) → Manta Serve(`127.0.0.1:8341/v1`) → 선택한 모델이다. 명시적으로 선택한 외부 백엔드나 별도 설정을 쓰는 앱은 독립적으로 동작한다. 아래 샌드박스의 예시 경로와 구분한다.

- [Tide 운영 현황](http://127.0.0.1:8342/#ecosystem)에서 기본 경로와 누적 처리 건수를 확인한다. [Reef 실행 추적](http://127.0.0.1:8340/#models)에서 Manta의 실행 기록을 확인한다.
- [Remora 콘솔](http://127.0.0.1:8343/console?page=connect)에 연결할 때는 `~/.config/remora/operator.key`를 사용한다. 로그인 전에는 데모 데이터가 보인다. 조회 키는 `metrics.key`이며 호출 키는 제품마다 다르다. 키는 채팅이나 URL에 붙여넣지 않는다.
- [systemd 사용자 서비스](../deploy/remora.service)는 `~/.local/bin/remora`와 `~/.config/remora/router.json`을 사용한다. 상태는 `systemctl --user status remora`로 확인한다. 운영 원장은 `~/.local/state/remora/ledger.sqlite`에 저장한다. 이 환경의 원가와 판매 단가는 0으로 설정돼 있다. 실제 이용료를 추정하지 않는다.
- 기본 경로 변경 전의 Manta 설정은 `~/.config/remora/manta-before.toml`에 보관한다. 복원할 때는 이후에 수정한 옵션을 확인하고 백엔드, 기본 URL과 호출 키를 함께 복원한다. 복원 후 새 세션에서 이전 경로를 확인한 다음 필요하면 `systemctl --user disable --now remora`로 중지한다.

## 제품별 요청 추적

[사용량](http://127.0.0.1:8343/console?page=usage)의 원장에서 제품별 요청 수와 입력·출력 토큰을 확인한다. 원장은 전체 기간을 집계한다. 토큰은 공급자가 보고한 모든 시도의 합이며 보고값이 없으면 대시로 표시한다. 전환으로 두 곳을 호출해도 고객 요청은 한 건이다. 아래의 시간별 통계는 선택한 기간에 한정된다.

| 제품 | 고객 키 | 기본 동작 |
| --- | --- | --- |
| Manta CLI | `manta.key` | native에서 DeepSeek 사용 |
| Manta IDE | `ide.key` | 새 채팅과 터미널은 native, 명시적 백엔드 유지 |
| Fin | `fin.key` | 실행기, 계획·검토 에이전트와 기본 E1 평가가 같은 고객으로 집계됨 |
| Arena | `arena.key` | 정해진 모델 ID만 평가하며 외부 전송은 동의 필요 |
| Manta 365 | `office.key` | 문서 생성 요청에 사용 |

### Reef에서 요청 추적

운영 원장의 `recent[].trace`를 [Reef 실행 분석](http://127.0.0.1:8340/#models)에 입력하면 Manta 턴과 서비스별 시도를 확인할 수 있다. `recent[].request`는 개별 HTTP 요청을 구별하는 키다. 한 턴에서 여러 번 요청하는 클라이언트는 같은 `X-Trace-Id` 아래 요청별로 별도 `Idempotency-Key`를 지정한다. 이 키를 생략하면 기본값이 Trace ID여서 같은 고객의 두 번째 요청이 중복으로 거절된다. [수집 설정과 진단 절차](../../llmops/docs/INTEGRATIONS.md)를 참고한다.

### 설치와 검증

1. [제품 설정 예시](../examples/manta-products.json)의 `/example`을 홈 디렉터리 절대 경로로 바꾼다. 기존 Serve의 모델 이름, 주소와 키 파일 경로를 확인한다. 신규 설치 시 `~/.config/remora`에 각 역할별로 `remora keygen`을 실행해 별도 키를 만든다. 예를 들어 `remora keygen "$HOME/.config/remora/ide.key"`로 IDE 키를 생성한다. 디렉터리는 0700, 키는 0600으로 유지한다. 같은 OS 사용자가 읽는 파일이므로 제품 구분과 정책 적용에 사용하며 시스템 사용자 간 격리는 제공하지 않는다.
2. `remora plan examples/manta-products.json examples/manta-cases.json`으로 아홉 가지 경로를 확인한다. 기존 원장에 배포할 때는 활성 규칙을 확인하고 운영자 콘솔에서 게시한다. 설정 파일의 초기 규칙만 바꿔도 기존 원장의 활성 버전은 유지된다.
3. [예비 서비스](../deploy/remora-fallback.service)의 llama-server와 GGUF 경로를 확인한다. 두 서비스 파일을 `~/.config/systemd/user/`에 설치하고 `systemctl --user daemon-reload`, `systemctl --user enable --now remora-fallback remora` 순으로 실행한다. 예비 모델은 같은 PC의 별도 프로세스라 PC나 Remora 자체가 중단되면 쓸 수 없다.
4. 최신 Manta를 설치하고 `~/.config/rustcode/config.toml`의 기본 백엔드를 `native`, 모델을 `DeepSeek-V4-Flash-Vision-Exp`, 기본 URL을 `http://127.0.0.1:8343/v1`로 설정한다. 제품 키는 이 URL과 `~/.config/remora/router.json`을 확인한 뒤 읽는다. 공용 `default_api_key`는 비워 둔다. IDE와 Fin은 자식 프로세스에 `MANTA_REMORA_CLIENT`로 고객 ID만 전달한다.
5. 제품들을 다시 시작하고 한 건씩 요청한 뒤 원장에서 고객 ID를 확인한다. 키가 누락됐을 때 다른 고객으로 대신 집계하지 않는다. 복원하려면 이전 바이너리와 그때의 설정을 함께 사용한다. 변경 전 원장 사본으로 현재 파일을 덮으면 이후 사용량 기록을 잃는다.

### 예비 모델의 범위

`manta` 고객이 짧은 일반 텍스트에 모델 별칭 `text-auto`를 명시하면 DeepSeek를 먼저 호출하고 재시도 가능한 장애 시 `smol-reserve`를 시도한다. 예비 모델은 SmolLM2 135M, 문맥 한도 2,048토큰이다. 도구가 포함된 요청에는 사용할 수 없다. native 코딩, Fin 업무, Arena 평가, 365 기본 경로는 고정 모델을 사용한다.

## 샌드박스 한 턴의 호출 경로

```text
Fin ── ACP ──▶ Manta native ── 고객 키 · chat ──▶ Remora
                                                  │
                                          지역 · 원가 · 마진
                                                  │
                                      고정 모델 ID · 서빙 키
                                                  ▼
                                           Remora Serving
                                           ├─ KR · vLLM
                                           └─ JP · Ollama

Reef ── 지표 전용 키 ──▶ GET /metrics
Reef ◀── Manta의 턴별 사용량 기록
```

Fin은 스레드별 ACP 세션을 관리하고 Manta는 도구와 대화 이력을 OpenAI 호환 요청으로 보낸다. Remora가 고객 규칙을 적용하고 Serve에는 고정 모델 ID를 지정한다. 지역과 로컬 전용 조건을 두 계층에서 검사한다. Serve는 런타임 상태와 할당별 동시 실행 수를 관리한다.

## 배포 전에 규칙 확인하기

```sh
./remora plan examples/router.json examples/cases.json
```

[라우터 설정](../examples/router.json)과 [검증 사례](../examples/cases.json)를 복사해 규칙을 수정한다. 예시 주소와 경로는 자리표시자다. 각 사례에 고객 ID, 요청 조건, 예상 입력·출력 토큰 수를 적는다. 실제 메시지는 필요 없다. `expect`에는 사용할 경로를 시도 순서로 최대 두 개 적거나 차단 사유 한 개를 문자열로 적는다.

| 설정 | 예상 결과 |
| --- | --- |
| 지역 제한 없음 | 원가 순으로 `jp-a`, `kr-a` |
| 한국 처리만 허용 | `kr-a`, `kr-b`. `kr-c`는 최소 마진 미달 |
| 로컬 전용과 스트리밍 도구 호출 | `kr-a` 한 곳 |
| 등록되지 않은 지역 | `region_not_allowed` |
| 고객이 비공개 고정 모델 직접 요청 | `model_not_allowed` |

종료 코드 0은 전체 일치, 1은 예상 결과 불일치, 2는 잘못된 입력이나 설정이다. 결과의 `actual`과 `plan.excluded`에서 경로와 제외 사유를 확인한다. 원가, 매출과 이익은 나노달러 추정치다.

`plan`은 설정 파일의 초기 규칙을 메모리에서 평가한다. 포트를 열거나 공급처를 조회하지 않고 키 파일과 기존 SQLite 파일도 읽지 않는다. 키 유효성, 실제 할당량, 최근 지연과 장애, 런타임 준비 상태는 검증 범위에서 빠진다. 이미 배포한 규칙은 운영자 콘솔 또는 `/admin/simulate`에서 확인한다. `check`는 각 공급처로 실제 생성 요청을 보낸다.

## 모의 공급자로 전체 HTTP 경로 실행하기

아래 명령은 Unix 셸에서 임시 디렉토리에 각 역할의 키를 만들고 종료할 때 정리한다. 셸의 명령 추적은 끈 상태로 실행한다.

```sh
(
  set -eu
  work=$(mktemp -d)
  trap 'rm -f "$work/operator.key" "$work/customer.key" "$work/reef.key"; rmdir "$work"' EXIT
  ./remora keygen "$work/operator.key"
  ./remora keygen "$work/customer.key"
  ./remora keygen "$work/reef.key"
  REMORA_TOKEN="$(cat "$work/operator.key")" \
  REMORA_CUSTOMER_TOKEN="$(cat "$work/customer.key")" \
  REMORA_METRICS_TOKEN="$(cat "$work/reef.key")" \
  ./remora sandbox --serving --fail-primary
)
```

샌드박스는 라우터, Serve, 모의 vLLM과 Ollama를 한 Rust 프로세스 안의 독립 루프백 HTTP 서버로 실행한다. 첫 줄은 라우터의 API 주소, 다음 두 줄은 운영 콘솔과 Serve 지표 주소다. 한국 모의 워커는 503을 반환하고 일본 모의 워커는 정상 응답한다. `--fail-primary`를 빼면 정상 경로를 시험할 수 있다. 샌드박스는 실제 도구 목록을 받아도 일반 텍스트로 답하며 전용 시험 함수 `remora_ping`만 호출 대상으로 사용한다.

별도 프로세스 배치 시에는 [Serve 설정](../serving/README.md)에 워커를 등록하고 라우터에서 `runtime`을 `manta-serve`로 설정한다. `upstreamModel`은 Serve의 고정 ID로 지정한다. Serve가 발급받은 클라이언트 키를 라우터의 해당 모델 `keyFile`에 연결한다.

## Manta와 Reef 연결 확인

- **Manta**의 네이티브 OpenAI 공급자에 첫 줄의 `/v1` 주소, 판매 모델 `chat`, 고객 키를 전달한다. Fin은 이 Manta를 ACP로 실행한다. 이 검증에서는 Manta의 턴 예산을 모델 호출 1회로 제한해 외부 재시도를 분리한다. 여러 모델 호출이 필요한 실제 에이전트 작업에는 별도 예산을 정한다.
- **Reef**의 `servingMonitor`에 `LLMOPS_SERVE_PORT`와 `LLMOPS_SERVE_TOKEN_FILE`을 전달한다. 각각 확인하려는 라우터 또는 Serve의 포트와 지표 키 파일을 가리킨다. 운영 설정에는 선택 사항인 `metricsTokenFile`을 지정한다. 키는 24자 이상의 공백 없는 ASCII 문자로 만들고 운영자, 고객, 공급처 키와 구분한다. 샌드박스에서는 두 서버가 임시 지표 키 하나를 공유한다.
- 지표 키로 인증하면 `GET /metrics`만 허용한다. 모델 ID, 준비 상태, 동시 실행 한도, 대기열과 처리 건수만 응답한다. 운영자 콘솔 로그인, 추론, 지갑과 규칙 열람에는 사용할 수 없다. Reef의 턴 기록은 Manta의 격리된 outbox에서 별도로 읽는다. 두 경로의 건수를 합쳐 과금하지 않는다.

## 회귀 시험

```sh
cargo test --locked -p remora --test ecosystem
REMORA_TEST_MANTA_BIN=../rustcode/target/debug/rustcode \
  cargo test --locked -p remora --test ecosystem native_manta_acp_turn -- --ignored
```

두 번째 시험은 지정한 로컬 Manta 실행 파일이 필요하다. 임시 HOME, 설정, 데이터 디렉토리와 작업 공간을 만들고 ACP 초기화부터 턴 완료까지 확인한다. [테스트 코드](../tests/ecosystem.rs)는 Fin과 동일한 ACP 요청을 직접 보내고 Reef가 읽는 지표 형식과 Manta의 내보내기 파일을 검사한다.

별도 로컬 연동 시험에서는 실제 Fin의 `MantaEngineBridge`와 Reef의 `servingMonitor`, `drainManta`를 임시 환경에서 실행했다. Manta가 모델을 한 번 호출했고 공급처 두 곳을 거쳐 고객 과금 한 건이 기록됐다. Reef의 메모리 저장소에 모델과 턴 기록이 각각 한 건씩 들어왔다. 실서비스, 실제 모델 품질, GPU 장치, 카드 결제는 이 시험에 포함되지 않는다.
