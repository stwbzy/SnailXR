#ifndef SNAILXR_ROBLOX_TEXT_INPUT_IPC_H_
#define SNAILXR_ROBLOX_TEXT_INPUT_IPC_H_

#include <cstdint>
#include <functional>
#include <string>
#include <string_view>
#include <vector>

namespace snailxr::roblox {

constexpr std::size_t kTextInputHeaderBytes = 14;
constexpr std::size_t kTextInputMaxUtf8Bytes = 480;

enum class TextInputAction : std::uint8_t {
  kInsert = 16,
  kBackspace = 17,
  kSubmit = 18,
  kDismiss = 19,
  kClear = 20,
};

struct TextInputIncoming {
  std::uint32_t session_id = 0;
  TextInputAction action = TextInputAction::kInsert;
  std::string text;
};

// Pure wire helpers (matching crates/snail-local-ipc/src/text_input_ipc.rs).
std::string ClampUtf8(std::string_view text,
                      std::size_t max_bytes = kTextInputMaxUtf8Bytes);
std::vector<std::uint8_t> EncodeTextInputOpen(std::uint32_t session_id,
                                              bool multiline, bool password,
                                              std::string_view text);
std::vector<std::uint8_t> EncodeTextInputSync(std::uint32_t session_id,
                                              std::string_view text);
std::vector<std::uint8_t> EncodeTextInputClose(std::uint32_t session_id);
bool DecodeTextInputIncoming(std::vector<std::uint8_t>* buffer,
                             TextInputIncoming* out, bool* malformed);

// Non-blocking Unix stream client for SnailXR's `text_input.sock`.
// Safe to construct even when `SNAILXR_TEXT_INPUT_SOCKET` is unset (no-op).
class TextInputIpcClient final {
 public:
  explicit TextInputIpcClient(std::string socket_path = {});
  ~TextInputIpcClient();

  TextInputIpcClient(const TextInputIpcClient&) = delete;
  TextInputIpcClient& operator=(const TextInputIpcClient&) = delete;

  static TextInputIpcClient FromEnv();

  bool enabled() const { return !socket_path_.empty(); }
  bool connected() const { return fd_ >= 0; }

  void SendOpen(std::uint32_t session_id, bool multiline, bool password,
                std::string_view initial_text);
  void SendSync(std::uint32_t session_id, std::string_view text);
  void SendClose(std::uint32_t session_id);
  void Poll(const std::function<void(const TextInputIncoming&)>& on_event);
  void Disconnect();

 private:
  bool EnsureConnected();
  bool SendBytes(const std::vector<std::uint8_t>& bytes);

  std::string socket_path_;
  int fd_ = -1;
  std::uint64_t next_connect_retry_ns_ = 0;
  std::vector<std::uint8_t> rx_buf_;
};

}  // namespace snailxr::roblox

#endif
