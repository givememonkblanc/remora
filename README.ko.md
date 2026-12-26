<p align="center">
  <img src="docs/brand/social.png" alt="Remora — Local LLM gateway and cost router" width="100%">
</p>

<p align="center">
  <a href="https://github.com/givememonkblanc/remora/actions/workflows/ci.yml"><img src="https://github.com/givememonkblanc/remora/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/givememonkblanc/remora/releases"><img src="https://img.shields.io/github/v/release/givememonkblanc/remora?include_prereleases&label=release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-blue.svg" alt="License: Apache-2.0"></a>
  <img src="https://img.shields.io/badge/Rust-single%20binary-orange.svg" alt="Rust · single binary">
  <a href="https://github.com/givememonkblanc/remora/stargazers"><img src="https://img.shields.io/github/stars/givememonkblanc/remora?style=social" alt="GitHub stars"></a>
</p>

<h3 align="center">요청마다 모델을 선택하고 실제 호출 비용을 확인하세요.</h3>

<p align="center">
  하나의 Rust 게이트웨이에서 <strong>OpenAI</strong>와 <strong>Anthropic</strong> 형식의 요청을 받습니다. 작업에 맞춰 로컬 모델과 외부 API를 선택하고, 장애 전환을 포함한 각 시도의 사용량과 추정 비용을 SQLite에 기록합니다.
</p>

<p align="center">
  <a href="#로컬-실행">로컬 실행</a> ·
  <a href="#운영-콘솔">운영 콘솔</a> ·
  <a href="#kpi와-벤치마크">벤치마크</a> ·
  <a href="docs/playground.html">라우팅 실험실</a> ·
  <a href="docs/sales-rules.md">판매 규칙</a> ·
  <a href="README.md">English</a>
</p>

---

<p align="center">
  <img src="docs/remora-demo.gif" alt="Remora 라우팅과 요청별 비용을 보여주는 운영 콘솔" width="100%">
  <br>
  <sub>운영 콘솔에서 모델 선택, 장애 전환과 시도별 비용 기록을 확인합니다. <a href="https://github.com/givememonkblanc/remora/releases/tag/v0.2.0">영상 보기</a></sub>
</p>

---

## 게이트웨이 구성

Remora(레모라)는 여러 공급처의 모델을 하나의 OpenAI 호환 API로 제공하는 자체 호스팅 Rust 라우터다. 고객은 모델명 하나로 호출하고, 운영자는 처리 지역과 공급처 우선순위를 설정한다. 허용한 범위 안에서 장애 전환을 처리하고 사용량과 매입 비용을 추정한다.

라우터 `remora`는 외부 API만으로도 실행할 수 있다. 직접 모델을 서빙할 때는 별도 프로세스인 Manta Serve(`remora-serving`), vLLM, Ollama를 연결한다. 운영자 키와 고객 키를 분리한다. 고객별로 판매 모델, 요청 한도, 처리 지역과 판매 단가를 설정하고 SQLite 원장에서 매출과 원가를 확인할 수 있다. 실제 결제와 청구서 발행은 별도 작업이다.

- 샌드박스의 `chat`은 A → B 순차 전환, `mock-a/chat`과 `mock-b/chat`은 공급자 고정이다. 모델별 큐와 카운터는 별칭과 고정 ID 호출이 공유한다.
- SSE 도구 호출, 중단 뒤 재전송 방지, 사용량 미보고, 공급자별 추정 비용과 지연을 시험한다. 같은 trace 아래 공급자 시도 두 건이 Reef용 최종 모델 요청 한 건에 대응하는지 Rust 통합 테스트에서 확인한다. Reef용 JSON 요약은 표준 출력으로 내보낸다.
- 네이티브 Manta는 OpenAI 호환 클라이언트로 호출하고, Fin은 ACP로 Manta를 실행한다. 이 샌드박스는 운영 서비스, 사용자 설정, Fin E1 데이터를 사용하지 않는다.

vLLM·Ollama 통신, 워커 배치와 vGPU 할당 설계는 [런타임·GPU 아키텍처](docs/runtime-and-gpu.md)에 있다. 실제 설정과 전환 조건은 [Serve 문서](serving/README.md), 비교 조사는 [게이트웨이 레퍼런스](serving/docs/gateway-references.md)에 있다.

## Fin · Manta · Reef 연동

```sh
./remora plan examples/router.json examples/cases.json
```

키나 공급처 연결 없이 지역, 로컬 전용, 도구 지원, 마진과 고객 권한을 검증한다. 경로 순서나 차단 사유가 예상과 다르면 종료 코드 1을 반환한다. `sandbox --serving --fail-primary`로 모의 vLLM 장애와 Ollama 전환을 재현한다. [실행 방법과 역할별 키, Manta ACP 검증](docs/ecosystem.md) · [공급처 재시도 대기](docs/sales-rules.md#공급처-재시도-대기)

## 같은 장애에서 지역과 마진을 바꿔 보기

[라우팅 실험실 HTML](docs/playground.html)을 내려받아 브라우저에서 열고 **한국어**를 선택한다. 설치나 키 없이 12가지 조합을 비교할 수 있다. [모바일 화면](docs/playground-mobile.png)

로컬에서 직접 검증하려면 Rust와 C 컴파일러가 있는 환경에서 다음 명령을 실행하고 출력된 주소를 연다.

```sh
./remora playground
```

![한국 공급처 장애 시 일본으로 전환하는 라우팅 실험실](docs/playground-ko.png)

1. **전체 · 15% · 장애**에서는 한국 공급처가 503을 반환하면 일본으로 전환한다. 두 번 시도하고 한 번만 과금한다. 한국 공급처의 사용량이 없어 전체 이익은 미확정이다.
2. **한국**으로 제한하면 장애가 나도 일본으로 보내지 않는다. 마지막 오류인 503을 반환하고 고객에게 과금하지 않는다.
3. **일본 · 50%**에서는 허용 지역에 최소 마진을 맞추는 공급처가 없다. 공급처 호출 전에 403으로 차단한다.

실험실은 시작할 때 실제 Rust 라우터와 로컬 모의 공급자로 각 조건을 시험한다. 매번 독립된 메모리 원장을 사용하고 모든 모의 서버를 닫은 뒤 결과만 제공한다. 화면에서 조건을 바꾸면 해당 실행 기록이 표시된다. `./remora playground --html > report.html`로 외부 통신 없이 열 수 있는 파일을 만든다. 실제 공급처 키, 모델 가중치, GPU, 카드 결제는 필요 없다.

## 선불 지갑과 모의 결제

`./remora sandbox --prepaid`에서 운영자 콘솔 **사용량 → 선불 지갑**을 연다. 충전 주문, 모의 승인, 요청 전 금액 확보, 실제 사용량 정산, 부분 환불과 공급자별 모의 매입을 시험할 수 있다. 실제 자금은 이동하지 않는다. [10만 원 충전 예시와 API](docs/prepaid.md) · [화면](docs/wallet.png) · [실제 카드 결제 설계안](docs/card-payments.md)

## 라우팅 규칙 아키텍처

![운영자 설정과 공급처 정보가 라우팅 규칙 엔진으로 들어가고, 조건에 맞는 공급처를 골라 호출한 뒤 사용량을 기록하는 흐름](docs/routing-architecture.png)

[편집용 SVG](docs/routing-architecture.svg) · [지역별 장애 전환 예시](#같은-모델을-여러-지역에서-제공하기) · [런타임과 GPU 배치](docs/runtime-and-gpu.md)

## KPI와 벤치마크

운영자 콘솔에서 **KPI**를 열면 1·6·24시간 단위로 원가 절감률, 매출총이익률, 고객 요청 성공률, 장애 전환 성공률을 확인할 수 있다. **모의 시험 실행**은 별도 로컬 공급처와 메모리 원장을 사용한다. 셸에서는 `./remora bench`로 시험한다. 릴리스 측정 명령과 지표별 산식은 [KPI 문서](docs/kpi.md)에 있다. [실행 화면](docs/kpi-console.png) · [모의 시험 기록](docs/benchmarks.json)

릴리스 빌드에서 `./target/release/remora bench --verify`로 메모리 원장의 10,000 RPS와 P95 추가 지연 1ms를 함께 확인한다. 세 번 중 한 번이라도 기준에 미달하면 종료 코드 1을 반환한다. 영속 원장의 목표와 검증 순서는 [처리량·지연 달성 전략](docs/throughput-plan.md)에 정리했다.

`./target/release/remora bench --isolated --verify`는 부하 발생기, 모의 공급자, 라우터를 각각 독립 프로세스로 실행한다. 직결·운영자·고객 요청의 처리량과 지연, 프로세스별 CPU 사용량을 비교한다. [분리 시험 방법과 지표](docs/kpi.md#프로세스-분리-시험)

파일 원장에서는 SQLite WAL과 `synchronous=FULL`을 사용한다. 운영자 콘솔 **KPI → SQLite 원장**에서 기록 대기, SQL 실행, 커밋에 걸린 시간과 기록 중단 여부를 확인할 수 있다. `./target/release/remora bench --wal --requests 256 --rps 1000 --concurrency 32`는 임시 디렉터리에 별도 원장을 만들어 모의 요청을 처리한다. [원장 기록과 장애 처리](docs/sales-rules.md#sqlite-기록과-장애-처리) · [파일 원장 비교 시험](docs/kpi.md#파일-원장-묶음-처리-비교)

## 고객별 판매 규칙

[규칙 설정과 원장 API](docs/sales-rules.md) · [규칙 콘솔 예시](docs/routing-console.png)

`./remora sandbox --fail-primary`를 실행하고 운영자 키로 콘솔에 연결한다. **라우팅**에서 `sample` 고객의 `chat` 모델을 선택한다. 허용 지역에 `kr`을 입력하고 **변경안 비교**를 누르면 일본 공급처를 제외한 이유와 변경 전후 예상 이익을 확인할 수 있다. 판매 단가와 마진, 예상 입력 비중, 공급처 순서를 화면에서 조정할 수 있다. 편집한 규칙을 배포하거나 이전 버전을 복원할 수 있다. **사용량**의 고객 원장은 운영자 요청을 제외하고 집계한다.

## 로컬 실행

두 바이너리는 `cargo build --workspace --locked`로 빌드한다. 개발용 `./remora`는 Cargo로 Rust 라우터를 실행한다. 프로젝트 디렉터리에서 아래 명령을 실행하면 인증 키를 준비할 필요 없이 모의 요청 한 건을 보낸다. 기본 데모는 첫 공급자가 응답한다. 두 번째 명령은 첫 공급자가 503을 반환한 뒤 두 번째가 응답하는 과정을 보여준다. 두 데모 모두 공급자별 시도, 지연, 토큰, 추정 비용을 출력한 후 임시 포트를 닫는다.

```sh
./remora demo
./remora demo --fail-primary
```

대화형 테스트에는 `./remora sandbox`를 사용한다. 환경 변수 `REMORA_TOKEN`에 24자 이상의 임시 키를 전달하면 첫 줄에 루프백 base URL이 출력된다. 운영자용 클라이언트에는 그 주소와 같은 키, 모델 `chat`을 지정한다. 고객 호출도 시험하려면 별도 환경 변수 `REMORA_CUSTOMER_TOKEN`에 다른 24자 이상의 임시 키를 전달한다. 생략하면 내부에서 임의 키를 생성해 화면과 시뮬레이터만 사용할 수 있다. 종료는 Ctrl-C다.

라우터 실행 명령은 `./remora route /절대/경로/config.json`이다. 기존 `serve` 명령도 HTTP 엔드포인트 설정으로 같은 라우터를 시작한다. 로컬 GGUF 서빙은 프로젝트 루트에서 `cargo run --locked -p remora-serving -- /절대/경로/serve-config.json`으로 따로 실행하고 Remora에는 그 서버의 고정 모델 ID를 등록한다. `runtime: "manta-serve"`로 지정하면 Rust 서빙은 별칭으로 들어온 중첩 요청을 400으로 거절한다.

설정 예시에서 키 파일과 주소는 배치 환경에 맞게 지정한다. `port` 생략 시 임시 루프백 포트를 사용한다.

```json
{
  "tokenFile": "/absolute/path/remora.key",
  "models": [
    {"id": "primary", "provider": "lab", "runtime": "vllm", "dataScope": "local", "contextWindow": 8192, "tools": true, "upstreamModel": "model-a", "baseUrl": "https://worker-a.example/v1", "keyFile": "/absolute/path/worker-a.key"},
    {"id": "backup", "provider": "edge", "runtime": "ollama", "dataScope": "external", "warmOnly": true, "upstreamModel": "model-b", "baseUrl": "https://worker-b.example/v1"}
  ],
  "aliases": {"chat": ["primary", "backup"]}
}
```

예시에서 일반 채팅은 두 후보를 사용할 수 있고, 도구 호출은 `primary`로만 간다. vLLM·Ollama는 `tools: true`로 도구 지원을 명시한다. `streaming: false`는 스트림 요청을 제외한다. `warmOnly: true`인 Ollama 모델은 적재가 확인돼야 선택된다. 인증된 `GET /metrics`에서 모델별 준비 상태와 대기 건수를 확인할 수 있다.

## 같은 모델을 여러 지역에서 제공하기

아래 설정에서 고객은 `chat`을 호출한다. `X-Remora-Region: kr`을 지정하면 `kr-a`가 503을 반환해도 `jp-a`는 건너뛰고 `kr-b`를 시도한다. 허용된 후보가 처음부터 없으면 403, 허용된 후보가 모두 실패하면 마지막 오류를 반환한다.

```json
{
  "tokenFile": "/absolute/path/remora.key",
  "allowedRegions": ["kr", "jp"],
  "models": [
    {"id": "kr-a", "region": "kr", "provider": "a", "upstreamModel": "same-chat", "baseUrl": "https://kr-a.example/v1"},
    {"id": "jp-a", "region": "jp", "provider": "a", "upstreamModel": "same-chat", "baseUrl": "https://jp-a.example/v1"},
    {"id": "kr-b", "region": "kr", "provider": "b", "upstreamModel": "same-chat", "baseUrl": "https://kr-b.example/v1"}
  ],
  "aliases": {"chat": ["kr-a", "jp-a", "kr-b"]}
}
```

- **운영자 정책** `allowedRegions`는 모든 요청과 고정 ID에 적용한다. 한국 안에서만 처리해야 한다면 `["kr"]`로 제한한다. 설정을 생략하면 전체 지역을 허용한다. 빈 배열과 `null`은 거부한다.
- **고객 요청** `X-Remora-Region`은 허용 범위 안에서 지역 하나를 지정한다. 헤더를 생략하면 허용된 지역 사이에서 전환할 수 있다. 지역 조건이 있으면 지역 미지정 모델은 제외한다. 지역명은 영문·숫자와 구분자 `-`로 구성하며 대소문자를 구별하지 않는다. `kr`과 `kr-seoul`은 서로 다른 값이다.
- **선택 순서** 지역과 로컬 전용 조건, 공급처 설정, 지원 기능을 반영한 뒤 최대 두 곳을 시도한다. 별도 요청 순서가 없으면 별칭에 적힌 순서를 따른다. 단가는 비용 계산에만 사용한다.
- **지역 확인** `region`은 운영자가 확인한 처리 위치를 등록하는 값이다. Remora가 물리적 위치나 데이터 보관 정책을 검증하지는 않는다. Rust Serve를 연결할 때는 양쪽의 고정 모델에 같은 지역을 등록한다.
- **로컬 실습** `./remora sandbox --fail-primary`에서 모의 공급처 A는 `kr`, B는 `jp`다. `chat`으로 호출하면 헤더 없이 200, `kr` 지정 시 503, `jp` 지정 시 200을 확인할 수 있다. 두 공급처 모두 로컬에서 실행된다.

## 운영 콘솔

`./remora sandbox`, `./remora route`, `remora-serving`이 출력하는 루프백 주소에서 `/console`을 연다. 샌드박스의 API 주소가 `http://127.0.0.1:<port>/v1`이라면 콘솔은 `http://127.0.0.1:<port>/console`이다. Rust 바이너리에 화면과 글꼴이 포함된다. [데스크톱 미리보기](docs/console.png) · [모바일 미리보기](docs/console-mobile.png) · [비교표](docs/console-compare.png)

- 로그인 전에는 **데모 데이터**가 표시된다. **게이트웨이 연결**에서 해당 프로세스의 운영자 키를 입력한다. 샌드박스에서는 `REMORA_TOKEN`을 사용한다. 브라우저에는 30분짜리 콘솔 전용 세션 쿠키를 발급한다. 연결 설정에서 로그아웃할 수 있다.
- 첫 화면은 모델 탐색이다. 상단 검색창에서 모델명·공급자·런타임을 찾고, 실행 환경·처리 지역·기능·컨텍스트 길이·가격·공급자로 필터링한다. 목록과 표 사이를 전환해 사용량·입력 단가·지연 시간 등을 비교한다. 단가는 100만 토큰당 USD로 표기한다. 데모의 단가와 사용량은 예시다. 실제 모델의 단가·문맥 한도는 등록 설정을 사용하며 미상은 `—`로 표시한다.
- 개요에서 최근 1·6·24시간의 요청 수, 성공률, 지연, 추정 비용을 확인한다. 화면 하단에서 15초 자동 새로고침을 켤 수 있다. 모델 상세에는 준비 상태와 대기·실행 수가 표시된다. 라우팅 화면에서 각 별칭의 후보 순서를 확인한다.
- 콘솔은 최종 모델 기준으로 한 요청을 한 번 집계한다. 이전 기간이 온전히 수집됐을 때만 증감률을 계산한다. 요청 기록에서 최근 100건을 모델·실패 여부로 필터링할 수 있다. 메모리에 보관하는 요청 요약은 최대 50,000건이고 재시작하면 초기화된다. 조회 범위는 비교 기간을 포함해 최대 48시간이다.
- 화면은 운영체제의 밝은 테마와 어두운 테마 설정을 따른다. [Pretendard 글꼴 라이선스](src/console/pretendard-OFL.txt)

## 요청별 공급자 선택

`POST /v1/chat/completions`에서 다음처럼 요청하면 `chat`의 등록 후보 중 `edge`부터 시도한다. 이 예시는 운영자 키 기준이다. 고객 키는 `order`를 지정할 수 없다. `provider` 필드는 Remora에서 소비한다.

```json
{
  "model": "chat",
  "messages": [{"role": "user", "content": "연결 확인"}],
  "provider": {"only": ["lab", "edge"], "order": ["edge"], "allow_fallbacks": true},
  "max_completion_tokens": 128
}
```

- `only`는 허용 목록, `order`는 우선순위다. 순위 밖의 후보는 기존 순서를 따른다. 공급자 이름은 모델 설정의 `provider`를 사용하고 생략하면 모델 ID를 사용한다. 고정 ID의 후보는 항상 하나다.
- `allow_fallbacks: false`는 한 후보만 허용한다. `order`가 있으면 첫 공급자에 고정된다. 비어 있는 목록, 미지원 옵션, 잘못된 형식은 400으로 거절한다.
- `X-Remora-Local-Only: true`는 해당 요청을 로컬로 제한한다. 설정 최상위의 `"localOnly": true`는 모든 요청에 적용하며 클라이언트가 해제할 수 없다. 제한된 요청은 모델 목록·메트릭·토큰 계산·추론·장애 전환 모두에서 외부 모델을 제외한다. 호출 가능한 로컬 모델이 없으면 채팅 요청은 403이다.
- 로컬 GGUF는 자동으로 로컬로 처리한다. HTTP 워커는 운영자가 실제 데이터 경로를 확인해 `"dataScope": "local"`로 지정한 경우만 로컬로 취급한다. 기본값은 `external`이다. Rust 서빙을 경유하면 라우터의 서빙 엔드포인트와 서빙의 실제 모델에 각각 정책을 설정한다.
- vLLM의 `contextWindow`는 선택 사항이다. 지정하면 해당 워커의 `/tokenize`에 채팅 입력과 도구 정의를 보내고 설정값과 워커 한도 중 작은 값을 사용한다. 출력 한도는 `max_tokens`와 `max_completion_tokens` 중 하나만 지정한다. 생략하면 남은 문맥 크기를 해당 시도에만 적용한다. 문맥 초과는 400, 토큰 계산 실패는 503이며 추론 전에 허용된 다음 후보를 선택할 수 있다.

## 관측과 검사

인증된 `GET /metrics`는 프로세스 시작 이후 모델별 누계를 제공한다. `usageReported`는 입력과 출력이 모두 보고된 건수다. `inputTokens`·`outputTokens`는 해당 건들의 합계이며 `usageMissing`은 사용량이 불완전한 HTTP 200 건수다. `estimatedMicroUsd`는 단가와 사용량이 모두 있는 `pricedRequests`건의 추정 비용 합계다. 계산 가능한 건이 없으면 `null`이다. `attemptMs`는 시도별 경과 시간의 합계, `firstTokenMs / firstTokenSamples`는 앞선 장애 전환 시간을 포함한 평균 첫 응답 지연이다. `fallbackAttempts`는 해당 모델이 두 번째 후보로 시도된 횟수다. 계층별 카운터는 독립적이다.

`./remora check /절대/경로/router-config.json`은 설정에 등록한 **각 엔드포인트로 실제 합성 요청을 전송**한다. 고정 모델로 JSON, 허용된 SSE, 명시된 도구 호출을 검사하고 모델별 성공 여부를 출력한다. 콜드 모델이 적재되거나 토큰 비용이 발생할 수 있으므로 격리 시험에는 모의 워커 설정을 사용한다. 종료 코드는 전체 성공 0, 검사 실패 1, 설정 오류 2다.

전체 옵션은 `./remora --help`, 회귀 테스트는 `cargo test --workspace --locked`로 확인한다.

[HTTP API](src/lib.rs) · [공급자 정책](src/policy.rs) · [라우팅과 장애 전환](src/proxy.rs) · [계측](src/meter.rs) · [모의 공급자](src/sandbox.rs) · [라우터 통합 시험](tests/router.rs) · [서빙 통합 시험](serving/tests/serving.rs)

## Arena 평가 기반 모델 자동 선택

`./remora plan examples/adaptive.json examples/adaptive-cases.json`으로 모의 점수를 사용한 여섯 시나리오를 확인한다. [Arena 평가 연결과 Reef 측정 방법](docs/adaptive.md)에 따라 고객별로 자동 선택을 켤 수 있다.

---

<p align="center">
  <strong>Manta 생태계</strong>
  <br>
  <a href="https://github.com/givememonkblanc/manta">Manta CLI</a> ·
  <a href="https://github.com/givememonkblanc/manta-ide">Manta IDE</a> ·
  <strong>Remora</strong> ·
  <a href="https://github.com/givememonkblanc/fin">Fin</a> ·
  <a href="https://github.com/givememonkblanc/manta-lab">Manta Lab</a> ·
  Manta Train (비공개)
</p>
