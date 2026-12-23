# Remora Serving · Manta Serve

로컬 모델을 실행하는 서빙 백엔드다. [Remora by Manta](../README.md)는 독립 프로세스에서 이 서버의 HTTP API를 호출할 수 있다.

Manta와 Fin에서 사용하는 네이티브 모델의 공통 진입점이다. Rust 바이너리 `remora-serving`이 OpenAI 호환 모델을 라우팅하고 로컬 GGUF 모델마다 llama-server를 실행한다. 각 모델은 독립된 동시 실행 한도, FIFO 대기열, 대기 시간과 생성 시간 제한을 갖는다. 로컬 프로세스가 종료되면 1초부터 최대 30초 간격으로 재시작한다.

## 같은 GPU를 쓰는 모델 등록

아래는 Serve 설정의 예시다. 운영자가 두 모델에 같은 할당 ID를 지정하면 모델별 `parallel`과 공유 한도를 함께 적용한다. 예시의 두 모델은 합쳐서 한 요청씩 실행한다. 장치 하나에 Serve를 하나 두고 이 장치의 요청을 모두 해당 Serve로 보낸다.

```json
{
  "port": 18345,
  "tokenFile": "/absolute/path/serve.key",
  "allocations": {"gpu-a": 1},
  "models": [
    {"id": "fast", "allocation": "gpu-a", "runtime": "vllm", "upstreamModel": "model-a", "baseUrl": "https://worker-a.example/v1"},
    {"id": "large", "allocation": "gpu-a", "runtime": "ollama", "upstreamModel": "model-b:latest", "baseUrl": "https://worker-b.example/v1"}
  ]
}
```

라우터에는 Serve의 주소와 고정 모델 ID를 등록한다. 서빙의 `/metrics`에서 할당 전체의 실행 수와 차단 상태를 확인한다. 워커가 장치 유실을 503과 `X-Remora-Allocation-State: unavailable`로 알리면 같은 할당의 신규 추론을 중지한다. 장치와 모델을 복구·검증한 뒤 Serve를 재시작하면 다시 수용한다. [동작과 수용 기준](../docs/runtime-and-gpu.md)

## 실행과 설정

프로젝트 루트에서 `cargo build --workspace --locked`와 `cargo test --workspace --locked`로 빌드하고 검사한다. `cargo run --locked -p remora-serving -- /절대/경로/config.json`으로 실행한다. Rust 서빙은 설정 파일 경로를 명시하며 `port`를 생략하면 임시 루프백 포트를 사용한다. 아래 예시의 원격 모델 주소와 [GGUF 모델](https://huggingface.co/unsloth/SmolLM2-135M-Instruct-GGUF), [llama-server](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) 경로는 설치 환경에 맞춰 지정한다.

```json
{
  "tokenFile": "/absolute/path/client.key",
  "llamaServer": "/absolute/path/llama-server",
  "models": [
    {
      "id": "remote-chat",
      "baseUrl": "https://provider.example/v1",
      "keyFile": "/absolute/path/upstream.key",
      "parallel": 4,
      "queue": 12,
      "queueMs": 15000,
      "timeoutMs": 240000
    },
    {
      "id": "smol-local",
      "gguf": "/absolute/path/SmolLM2-135M-Instruct-Q4_K_M.gguf",
      "keyFile": "/absolute/path/engine.key",
      "port": 18341,
      "threads": 2,
      "context": 2048,
      "parallel": 1,
      "queue": 4,
      "queueMs": 12000,
      "timeoutMs": 120000
    }
  ]
}
```

클라이언트용 키는 24자 이상의 난수로 정하고 로컬 엔진용 키를 별도로 생성한다. 설정 디렉터리는 권한 0700, 키 파일은 0600으로 관리한다. 원격 모델은 HTTPS 또는 루프백 HTTP 주소와 공급자의 실제 모델 ID를 사용한다. 무인증 상위 서버는 해당 항목의 `keyFile`을 생략할 수 있다. Rust 프로세스는 시작 시 설정을 읽는다.

`GET /healthz`는 프로세스 상태를 반환한다. 나머지 경로에는 클라이언트 Bearer 키가 필요하다. `GET /v1/models`는 등록된 모델 목록, `GET /metrics`는 각 엔진의 모델 목록을 확인한 준비 상태와 카운터를 반환한다. `POST /v1/chat/completions`는 일반 JSON과 SSE, 도구 호출을 지원한다. 대기 한도나 대기 시간을 넘기면 429가 반환된다. 응답 시작 전 생성 제한 초과는 504이며 스트리밍 도중에는 연결이 종료된다. 고정 ID 요청은 한 모델로 전달한다. 별칭은 아래에 지정한 후보로 전환할 수 있다. 전송 완료 건수는 응답 전송이 끝난 횟수다. 답변 품질은 Manta 인수 검사에서 평가한다.

## 멀티 모델 라우팅

서비스 경계, 요청 수명, 장애 전환 책임과 Reef 수집 제안은 [게이트웨이 아키텍처](docs/architecture.md)에 정리했다.

기존 설정의 최상위에 선택적 `aliases`를 추가할 수 있다. 예를 들어 `"aliases": {"chat": ["primary", "backup"]}`은 등록된 두 모델 ID를 순서대로 사용한다. `GET /v1/models`는 별칭과 고정 ID를 함께 반환한다. 각 후보는 고정 ID 호출과 같은 FIFO·슬롯·생성 제한 시간을 사용하며 `/metrics`는 실제 모델 단위로 집계한다.

| 모델 설정 | 의미 |
|---|---|
| `id` | Serve에 등록하는 고유 ID. 별칭은 이 ID를 참조한다. |
| `upstreamModel` | 원격 API에 전달하고 준비 상태 조회에 사용하는 모델명. 생략하면 `id`다. 로컬 GGUF는 `id`를 엔진 이름으로 사용한다. |
| `provider` | 시도 기록용 공급자 이름. 생략하면 `id`다. |
| `inputMicroUsd`, `outputMicroUsd` | 입력·출력 **토큰 한 개당** 마이크로달러(USD의 백만분의 일). 0과 미설정을 구분한다. |

별칭에 여러 지역의 모델을 등록할 수 있다. [지역 정책](../README.ko.md#같은-모델을-여러-지역에서-제공하기)과 요청 조건을 통과한 후보 중 최대 두 곳을 시도한다. [공급자 정책과 vLLM 문맥 검사](../README.ko.md#요청별-공급자-선택)는 두 Rust 바이너리에 공통으로 적용된다. 첫 후보의 문맥 한도 초과·토큰 계산 실패, 큐가 가득 찼거나 대기가 만료된 경우, 로컬 엔진이 준비되지 않은 경우, 상위 서버가 429·502·503·504를 반환한 경우에만 다음 후보를 호출한다. Serve 자체 생성 시간 초과, 모호한 연결 오류, 요청 취소, 이미 시작된 스트림은 재전송하지 않는다.

별칭 요청과 공급자 이름 또는 단가가 지정된 고정 모델 요청은 CLI에서 시도별 기록과 최종 모델 요청 요약을 각각 한 줄씩 남긴다. 같은 trace로 두 기록을 연결한다. 추정 비용은 보고된 토큰과 설정 단가로 계산하며 어느 쪽이든 누락되면 `null`이다. 키·본문·도구 인수는 기록 필드에 포함하지 않는다. [Rust 계측기](../src/meter.rs)가 Reef 모델 요청 형식에 맞춰 요약을 생성한다. 운영 Reef DB 수집은 별도 연동이다.

임시 포트에서 Remora와 모의 공급자를 실행하는 방법은 [격리 샌드박스](../README.md)에 있다. 라우팅 정책을 비교한 근거는 [유사 서비스 조사](docs/gateway-references.md)에 정리했다.
