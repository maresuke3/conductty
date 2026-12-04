# リリースと配布

通常の `main` ブランチへの push ではリリースビルドは走りません。リリースタグの push または GitHub Actions の `workflow_dispatch` によって、GitHub Actions（[`.github/workflows/release.yml`](../.github/workflows/release.yml)）上でビルドと GitHub Release 作成を実行します。

## 1. 3 OS 一斉リリース（Windows / macOS / Linux）

```bash
git tag v0.1.0
git push origin v0.1.0
```

## 2. OS 個別リリース（Windows のみ / macOS のみ / Linux のみ）

### 方法A: OS サフィックス付きタグで個別リリース

```bash
# Windows のみビルド・リリース
git tag v0.1.0-windows && git push origin v0.1.0-windows

# macOS (.pkg / .tar.gz) のみビルド・リリース
git tag v0.1.0-macos && git push origin v0.1.0-macos

# Linux のみビルド・リリース
git tag v0.1.0-linux && git push origin v0.1.0-linux
```

### 方法B: 同一タグ（例: `v0.1.0`）に対して特定 OS だけビルド・追加反映

GitHub の Actions 画面（`Release` ワークフローの **Run workflow**）または `gh` CLI から `platform`（`all` / `windows` / `macos` / `linux`）を指定して実行できます。

```bash
gh workflow run release.yml -f tag=v0.1.0 -f platform=windows
gh workflow run release.yml -f tag=v0.1.0 -f platform=macos
gh workflow run release.yml -f tag=v0.1.0 -f platform=linux
```

---

## 3. macOS 配布方針（Homebrew Tap・署名）

macOS 向けには Apple Developer Program による有償の署名・公証を行わず、**アドホック署名 + Homebrew Tap（Cask）** による配布方針としています。

- **Tap リポジトリ構成**: `maresuke3/homebrew-tap`（`Casks/conductty.rb`）を用意し、`aarch64-apple-darwin` / `x86_64-apple-darwin` の `.pkg`（または `.tar.gz`）と `SHA256SUMS*.txt` に合わせて更新します。
- **ユーザー向け導入手順**: `--no-quarantine` オプション付きでインストールすることで、手動の `xattr -cr` を不要にします。

```bash
brew tap maresuke3/tap
brew install --cask --no-quarantine conductty
```

- **自己アップデート時の権限維持**: `conductty update` 実行時はローカル自己署名証明書（`Conductty Local Signing`）で `.app` を自動再署名するため、Downloads / Desktop などの macOS プライバシー権限が維持されます（旧版からの初回移行時のみ `conductty update --re-sign` を 1 回実行してください）。
- **Intel Mac サポート方針**: 最初のメジャーリリース（`v1.0.0`）完了までは `aarch64-apple-darwin` / `x86_64-apple-darwin` の両方を対象とし、メジャーリリース完了後は Intel Mac（`x86_64-apple-darwin`）を非対応（Apple Silicon のみ）とする。
