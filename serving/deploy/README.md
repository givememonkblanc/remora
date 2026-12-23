# Rust Serve 사용자 서비스

현재 [사용자 서비스](manta-serve.service)는 `~/.local/bin/remora-serving`과 `~/.config/manta-serve/config.json`을 사용한다. Remora 저장소 루트에서 `cargo build --release --locked -p remora-serving` 후 실행 파일을 설치한다. 설정 형식은 [Serve 안내](../README.md)를 따른다. 기존 사용자 서비스 파일 변경 시 systemd 사용자 설정도 다시 읽어야 한다.

MLOps CPU 라우터를 연결할 때는 먼저 MLOps의 `deploy/manta-mlops-worker.service`를 구성한다. `~/.config/manta-serve/mlops.key`에 기존 클라이언트 키와 다른 24자 이상의 임의 인증 값을 만들고 접근 권한을 0600으로 제한한다. Serve의 models에 다음 항목을 추가하고 keyFile을 실제 절대 경로로 지정한다.

```json
{"id":"manta-cpu-route","baseUrl":"http://127.0.0.1:18449/v1","keyFile":"/absolute/path/mlops.key","parallel":1,"queue":4,"queueMs":1500,"timeoutMs":5000,"dataScope":"local","streaming":false,"tools":false}
```

검증은 MLOps의 `./manta-mlops architecture`와 `./manta-mlops served`로 할 수 있다. 전환 전의 사용자 환경 기록을 아래에 남긴다.

# Manta Serve 기존 사용자 환경 기록

아래는 기존 환경 전용이다. 새 Rust 라우터의 실행 방법은 [Remora Serving](../README.md)을 참고한다.

## 기존 사용자 서비스의 경로

- 서비스는 `http://127.0.0.1:8341/v1`에서 수신한다. Manta 네이티브 CLI와 이를 실행하는 Fin의 ACP 세션은 사용자 설정을 읽는다. AGY 및 Codex는 각 도구의 자체 서빙 경로를 사용한다.
- `DeepSeek-V4-Flash-Vision-Exp`는 기존 18098 터널을 이용한다. 동시 4건, 대기 12건으로 시작한다. 터널은 별도의 서비스가 관리한다.
- `smol-local`은 이 PC에서 CPU 스레드 2개와 2,048 토큰 문맥으로 실행하는 소형 모델이다. 동시 1건, 대기 4건이다. 짧은 생성과 장애 시험에 사용한다. [모델 파일](https://huggingface.co/unsloth/SmolLM2-135M-Instruct-GGUF) · [llama.cpp 서버](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)
- [Reef의 Manta · 모델 요청](http://127.0.0.1:8340/#models)에서 모델별 준비 상태, 실행·대기 건수와 서버 시작 이후 통계를 확인한다. Manta의 턴 파일이 토큰·도구·검증 이력을 제공한다. Serve에서 직접 생성한 요청은 서버 카운터에만 포함된다.

## 실행과 설정

프로젝트 루트에서 `cargo build --workspace --locked`와 `cargo test --workspace --locked`로 빌드하고 검사한다. `cargo run --locked -p remora-serving -- /절대/경로/config.json`으로 실행한다. Rust 서빙은 설정 파일 경로를 명시하며 `port`를 생략하면 임시 루프백 포트를 사용한다. 기존 사용자 서비스의 [Bun 유닛](manta-serve.service)은 이전 실행 경로를 사용한다. 아래는 해당 서비스의 설정 형식이다.

```json
{
  "port": 8341,
  "tokenFile": "/absolute/path/client.key",
  "llamaServer": "/absolute/path/llama-server",
  "models": [
    {
      "id": "DeepSeek-V4-Flash-Vision-Exp",
      "baseUrl": "http://127.0.0.1:18098/v1",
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

```sh
python3 - <<'PY'
import json, urllib.request
from pathlib import Path
token = (Path.home() / ".config/manta-serve/client.key").read_text().strip()
body = {"model": "smol-local", "messages": [{"role": "user", "content": "2 + 2 ="}], "max_tokens": 16}
req = urllib.request.Request("http://127.0.0.1:8341/v1/chat/completions",
    data=json.dumps(body).encode(), headers={"Content-Type": "application/json", "Authorization": "Bearer " + token})
with urllib.request.urlopen(req, timeout=130) as response:
    print(json.load(response)["choices"][0]["message"]["content"])
PY
```

