# 네이버 재입고 모니터

## Tauri 데스크톱 앱

![상품 URL 입력, 재고 필터와 모니터 실행 버튼이 있는 Windows 앱](docs/desktop.png)

상품 링크만으로 등록하려면 데스크톱 앱을 사용하세요. GUI는 YAML이나 알림 키 없이 시작합니다. 기존 Python 프로그램과 Rust CLI도 계속 사용할 수 있습니다.

### Windows에서 실행하기

Chrome과 버전이 맞는 ChromeDriver, WebView2 Runtime이 필요합니다. ChromeDriver는 PATH에 넣거나 `CHROMEDRIVER_PATH`로 지정하세요. Chrome이 기본 위치에 없을 때는 `CHROME_BINARY`를 설정하세요. 소스 빌드에는 Rust와 C/C++ 빌드 도구도 필요합니다. 아래 명령은 저장소 루트에서 실행합니다.

```powershell
Set-Location rust
cargo run --locked --release --features desktop --bin restock-desktop
```

실행 파일만 만들려면 `cargo build --locked --release --features desktop --bin restock-desktop`을 사용합니다. Windows GNU 빌드에서 `WebView2Loader.dll`이 생성되면 실행 파일과 함께 두세요. 기본 CLI 빌드에는 Tauri가 필요 없습니다.

### 사용 순서

1. `https://brand.naver.com/스토어/products/상품번호` 형식의 공개 상품 주소를 붙여넣고 **상품 등록**을 누릅니다. 모바일 브랜드스토어 주소도 지원합니다. 여러 스토어의 상품을 하나씩 추가할 수 있습니다.
2. 앱이 별도 Chrome 세션에서 해당 상품 페이지를 열고 상품명과 채널 ID를 찾습니다. 같은 상품 번호에 대응하는 페이지 요청을 먼저 확인하고, 없으면 해당 상품에 연결된 페이지 초기 데이터를 확인합니다. 후보가 하나일 때 그 채널에서 재고를 다시 확인해 등록합니다. 상품명이 비어 있으면 스토어와 상품 번호로 표시합니다.
3. **한 번 확인**으로 전체 상품을 갱신하거나 **모니터 시작**으로 계속 확인합니다. 기본 3개, 최대 4개씩 조회하고 한 주기가 끝나면 5~10분 대기합니다. 상품을 변경하거나 설정을 저장하려면 먼저 모니터를 중지하세요.
4. **알림 기록**에서 최근 재입고 50건을 확인합니다. 첫 등록 시 이미 판매 중인 상품에 대해서는 알리지 않습니다. 이후 품절에서 판매 중으로 바뀌면 앱에 기록하고 PC 알림을 요청합니다. OS 알림 설정에 따라 화면에 표시되지 않을 수 있습니다.

앱을 닫으면 모니터링도 종료됩니다. 목록과 설정은 앱의 로컬 데이터 폴더(`kr.jossi.restock`)에 있는 `monitor.sqlite`에 저장합니다. 별도 폴더를 지정하려면 실행할 때 `--data-dir` 뒤에 폴더 경로를 넘기세요. Python JSON과 CLI의 YAML·SQLite는 자동으로 가져오지 않습니다.

### 알림과 지원 범위

- 외부 알림은 선택 사항입니다. Discord는 `DISCORD_WEBHOOK_URL`, Telegram은 `TELEGRAM_BOT_TOKEN`과 `TELEGRAM_CHAT_ID`를 앱 실행 전에 환경변수로 지정하고 **설정**에서 켜세요. GUI는 CLI의 `.env`를 읽지 않습니다. 키는 웹 화면으로 보내거나 목록 DB에 저장하지 않습니다.
- 모바일 주소와 PC 주소는 같은 주소로 정리하고 추적용 매개변수를 제거합니다. 단축 주소, 일반 스마트스토어, 로그인 전용 페이지 등은 지원하지 않습니다. 다른 스토어의 추천 상품 데이터는 채널 판정에 사용하지 않습니다.
- 페이지 구조가 바뀌거나 채널이 불명확하면 등록하지 않습니다. 사이트에서 인증이나 요청 제한을 알리면 조회를 멈추고 대기합니다. 로그인을 대행하거나 접근 제한을 우회하지 않습니다.
- **검증**에 사용한 `python bench/compare.py`는 아래의 로컬 비교 외에 실제 Chrome으로 로컬 상품 페이지를 열어 채널 추출, 초기 데이터 사용, 모호하거나 누락된 채널 거부와 429 대기를 점검합니다. 실제 네이버 페이지와 외부 알림 전송은 테스트에 포함하지 않습니다.

## Rust CLI

Python GUI와 CLI는 그대로 사용할 수 있습니다. Rust 버전은 한 Chrome 세션에서 여러 네이버 브랜드스토어의 상품을 묶어서 조회하고, 재입고되면 Discord 또는 Telegram으로 알립니다. 조회 동시성은 모든 스토어를 합쳐 기본 3개, 최대 4개입니다.

## 시작하기

Rust 1.94로 검증했습니다. Chrome 또는 Chromium, 버전이 맞는 ChromeDriver, Rust 빌드 도구와 C 컴파일러가 필요합니다. Linux에서 빌드할 때는 OpenSSL 개발 패키지와 pkg-config도 준비하세요. ChromeDriver를 PATH에 넣거나 `CHROMEDRIVER_PATH`로 경로를 지정합니다. 필요하면 `CHROME_BINARY`로 브라우저 경로도 지정할 수 있습니다.

저장소 루트에서 다음 명령을 실행합니다.

```sh
cd rust
cargo build --release --locked
```

1. [예제](config.example.yaml)를 같은 디렉터리에 `config.yaml`로 복사합니다. 기존 Python 설정을 쓸 때는 복사 없이 `--config ../config.yaml`을 지정해도 됩니다.
2. 스토어별로 `slug`, `channel_id`, `products`를 입력합니다. Chrome 개발자 도구의 Network 탭에서 해당 상품 페이지의 `/n/v2/channels/{channel_id}/products/{product_id}` 요청을 확인하세요. 채널 ID는 스토어마다 한 번씩 직접 설정합니다.
3. 상품마다 이름과 숫자 ID 또는 상품 URL 중 하나를 입력합니다. URL은 해당 스토어의 `brand.naver.com`과 `m.brand.naver.com`만 지원합니다. 쿼리와 프래그먼트는 버립니다. 일반 스마트스토어, 단축 URL과 로그인 전용 상품은 지원 범위에서 제외했습니다.
4. [환경변수 예제](../.env.example)를 설정 파일과 같은 디렉터리에 `.env`로 복사하고 활성화한 채널의 값을 바꿉니다. Discord는 `DISCORD_WEBHOOK_URL`, Telegram은 `TELEGRAM_BOT_TOKEN`과 `TELEGRAM_CHAT_ID`가 필요합니다. 프로세스 환경변수가 우선합니다. 활성화된 모든 채널이 모든 상품의 알림을 받습니다.

```sh
# 로컬 설정만 검사
cargo run --release --locked -- --config config.yaml --check-config

# 한 번 조회하고 전송할 시간이 된 알림 처리
cargo run --release --locked -- --config config.yaml --once

# 계속 실행하고 Ctrl+C로 종료
cargo run --release --locked -- --config config.yaml
```

`--once`와 연속 실행은 실제 사이트에 접속하고 알림을 보낼 수 있습니다. `--once`는 상품을 전부 확인하지 못하면 실패 코드로 종료합니다. 전송 실패는 로그에 기록하고 재시도 시각이 미래인 건은 다음 실행에 처리합니다.

## 상품 수와 대기 시간

- 기존 Python은 한 스토어의 상품을 차례대로 확인합니다. Python과 Rust 모두 등록 수에 고정 상한이 없습니다. 두 버전에서 1,000개 설정을 읽는 것까지 검증했습니다. Python의 `max_pending_alerts: 100`은 전송 실패 알림의 대기 한도입니다.
- Rust에서는 기존 `store` + `products` 또는 새 `stores` 형식 중 하나를 선택합니다. 채널 ID와 상품 번호가 모두 같은 중복 항목은 거부합니다.
- `monitor.concurrency`를 1~4로 지정합니다. 세 개씩 12개를 조회하면 네 묶음이 됩니다. 기본 `between_products_*_seconds`는 묶음 사이에 2~5초씩 세 번 적용됩니다. 한 주기를 마치면 300~600초 기다립니다. 상품 수가 늘면 한 주기도 길어집니다.
- 401, 403, 429를 받으면 이미 보낸 묶음의 결과만 반영하고 추가 조회와 재시도를 멈춥니다. 기본 대기 시간은 인증 오류 15분, 요청 제한 30분입니다. 더 긴 `Retry-After`가 있으면 그 값을 따릅니다. 재실행해도 대기 시간이 유지됩니다. 서비스의 이용 조건을 확인하고 제한이 발생하면 동시성을 낮추세요.

## 기존 버전에서 전환할 때

- Python을 먼저 종료하세요. 두 버전을 동시에 실행하면 요청과 알림이 중복될 수 있습니다. Rust는 Python JSON과 별도인 SQLite DB에서 시작합니다. Python의 대기 알림이나 마지막 재고 기록은 이관되지 않습니다. 기존 설정을 쓰면 `state_file` 경로에 `.rust.sqlite`가 붙습니다. 새 예제는 `var/monitor.sqlite`를 사용합니다.
- 첫 조회에서 판매 중인 상품은 기본적으로 알리지 않습니다. 첫 조회에도 받으려면 `notify_initial_in_stock: true`로 바꿉니다. 응답이 모순되거나 누락되면 마지막으로 확인한 재고를 유지합니다.
- 재고 변경과 알림 예약을 한 트랜잭션으로 저장합니다. 같은 상품·채널 조합에는 최신 알림 한 건만 대기합니다. 다시 품절이 확인되면 아직 전송하지 않은 건을 취소합니다. 설정에서 삭제한 상품이나 비활성화한 채널의 대기 건도 다음 실행 때 정리합니다.
- 연속 실행에서는 재고 조회가 쉬는 동안에도 두 알림 채널이 독립적으로 재시도합니다. 전체 시도 한도는 채널별 기본 6회입니다. 전송 성공 직후 DB 기록 전에 강제 종료되면 재시작 시 중복될 수 있습니다.
- Rust는 콘솔에 기록합니다. Python의 GUI, 파일 로그 회전, `timezone`, `max_immediate_attempts`, `max_pending_alerts` 설정은 사용하지 않습니다. Python으로 돌아갈 때는 Rust를 종료하고 기존 Python 설정과 상태 파일을 다시 사용하세요.

## 로컬 성능 비교

Windows에서 Chrome 159와 같은 로컬 HTTP 서버로 상품 12개를 확인했습니다. 응답 지연은 상품별 80~90ms로 고정했습니다. 브라우저 시작, 준비용 첫 주기, 상품·묶음 사이 대기와 외부 알림 전송을 제외하고 실제 브라우저 조회와 상태 저장을 포함했습니다. 각 조건에서 7회 측정한 한 주기의 중앙값입니다.

| 구현 | 서버에서 관측한 최대 동시 요청 | 중앙값 | 최솟값~최댓값 |
| --- | ---: | ---: | ---: |
| Python + JSON | 1 | 1,155.2ms | 1,149.7~1,167.1ms |
| Rust + SQLite | 1 | 1,179.4ms | 1,170.1~1,215.5ms |
| Rust + SQLite | 3 | 437.5ms | 422.0~484.1ms |
| Rust + SQLite | 4 | 340.4ms | 324.0~364.2ms |

순차 조회에서는 Python이 조금 빨랐습니다. Rust 기본값에서는 여러 요청의 대기 시간이 겹쳐 한 주기가 62.1% 짧아졌습니다. 저장 방식과 브라우저 제어 방식도 다릅니다. 이 수치로 실제 네이버 응답 속도, 허용 요청량 또는 알림 도착 시간을 예측할 수 없습니다.

### 재현 방법

`rust/`에서 다음 명령을 실행합니다. 비교용 Python 환경은 Python 3.11 이상이며 저장소 루트의 패키지를 설치합니다. ChromeDriver 경로는 환경변수로 지정하세요. 별도의 스토어 계정이나 알림 키가 필요 없습니다.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --release --locked
python -m pip install -e ..
python bench/compare.py
```

[비교 스크립트](bench/compare.py)는 일반 테스트에서 건너뛰는 Chrome 통합 테스트를 별도로 실행합니다. 상품별 요청 횟수, 동시 요청 수, 응답 순서가 달라질 때의 상태, 두 스토어에서 같은 상품 번호를 쓰는 경우와 429 발생 후 추가 요청 중단을 확인합니다. 실제 네이버·Discord·Telegram을 호출하지 않습니다.
