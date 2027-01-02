#include "text_input_ipc.h"

#include <errno.h>
#include <fcntl.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace snailxr::roblox {
namespace {

constexpr char kMagic[4] = {'S', 'X', 'T', 'I'};
constexpr std::uint8_t kVersion = 1;
constexpr std::uint8_t kKindOpen = 1;
constexpr std::uint8_t kKindSync = 2;
constexpr std::uint8_t kKindClose = 3;
constexpr std::uint8_t kFlagMultiline = 1U << 0U;
constexpr std::uint8_t kFlagPassword = 1U << 1U;
constexpr std::uint64_t kReconnectBackoffNs = 1000000000ULL;

std::uint64_t MonotonicNs() {
  struct timespec ts {};
  if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
    return 0;
  }
  return static_cast<std::uint64_t>(ts.tv_sec) * 1000000000ULL +
         static_cast<std::uint64_t>(ts.tv_nsec);
}

std::vector<std::uint8_t> EncodeRaw(std::uint8_t kind, std::uint8_t flags,
                                    std::uint32_t session_id,
                                    std::string_view text) {
  const std::string clamped = ClampUtf8(text);
  const auto len = static_cast<std::uint16_t>(clamped.size());
  std::vector<std::uint8_t> out;
  out.reserve(kTextInputHeaderBytes + len);
  out.push_back(static_cast<std::uint8_t>(kMagic[0]));
  out.push_back(static_cast<std::uint8_t>(kMagic[1]));
  out.push_back(static_cast<std::uint8_t>(kMagic[2]));
  out.push_back(static_cast<std::uint8_t>(kMagic[3]));
  out.push_back(kVersion);
  out.push_back(kind);
  out.push_back(flags);
  out.push_back(0);
  out.push_back(static_cast<std::uint8_t>(session_id & 0xffU));
  out.push_back(static_cast<std::uint8_t>((session_id >> 8U) & 0xffU));
  out.push_back(static_cast<std::uint8_t>((session_id >> 16U) & 0xffU));
  out.push_back(static_cast<std::uint8_t>((session_id >> 24U) & 0xffU));
  out.push_back(static_cast<std::uint8_t>(len & 0xffU));
  out.push_back(static_cast<std::uint8_t>((len >> 8U) & 0xffU));
  out.insert(out.end(), clamped.begin(), clamped.end());
  return out;
}

}  // namespace

std::string ClampUtf8(std::string_view text, std::size_t max_bytes) {
  if (text.size() <= max_bytes) {
    return std::string(text);
  }
  std::size_t end = max_bytes;
  while (end > 0 &&
         (static_cast<unsigned char>(text[end]) & 0xc0U) == 0x80U) {
    --end;
  }
  return std::string(text.substr(0, end));
}

std::vector<std::uint8_t> EncodeTextInputOpen(std::uint32_t session_id,
                                              bool multiline, bool password,
                                              std::string_view text) {
  std::uint8_t flags = 0;
  if (multiline) flags |= kFlagMultiline;
  if (password) flags |= kFlagPassword;
  return EncodeRaw(kKindOpen, flags, session_id, password ? std::string_view{} : text);
}

std::vector<std::uint8_t> EncodeTextInputSync(std::uint32_t session_id,
                                              std::string_view text) {
  return EncodeRaw(kKindSync, 0, session_id, text);
}

std::vector<std::uint8_t> EncodeTextInputClose(std::uint32_t session_id) {
  return EncodeRaw(kKindClose, 0, session_id, {});
}

bool DecodeTextInputIncoming(std::vector<std::uint8_t>* buffer,
                             TextInputIncoming* out, bool* malformed) {
  if (malformed != nullptr) *malformed = false;
  if (buffer == nullptr || out == nullptr ||
      buffer->size() < kTextInputHeaderBytes) {
    return false;
  }
  const auto* hdr = buffer->data();
  if (std::memcmp(hdr, kMagic, 4) != 0 || hdr[4] != kVersion) {
    if (malformed != nullptr) *malformed = true;
    return false;
  }
  const std::uint8_t kind = hdr[5];
  if (kind < static_cast<std::uint8_t>(TextInputAction::kInsert) ||
      kind > static_cast<std::uint8_t>(TextInputAction::kClear)) {
    if (malformed != nullptr) *malformed = true;
    return false;
  }
  const std::uint32_t session_id =
      static_cast<std::uint32_t>(hdr[8]) |
      (static_cast<std::uint32_t>(hdr[9]) << 8U) |
      (static_cast<std::uint32_t>(hdr[10]) << 16U) |
      (static_cast<std::uint32_t>(hdr[11]) << 24U);
  const std::size_t text_len =
      static_cast<std::size_t>(hdr[12]) |
      (static_cast<std::size_t>(hdr[13]) << 8U);
  if (text_len > kTextInputMaxUtf8Bytes) {
    if (malformed != nullptr) *malformed = true;
    return false;
  }
  const std::size_t total = kTextInputHeaderBytes + text_len;
  if (buffer->size() < total) {
    return false;
  }
  out->session_id = session_id;
  out->action = static_cast<TextInputAction>(kind);
  out->text.assign(reinterpret_cast<const char*>(hdr + kTextInputHeaderBytes),
                   text_len);
  buffer->erase(buffer->begin(),
                buffer->begin() + static_cast<std::ptrdiff_t>(total));
  return true;
}

TextInputIpcClient::TextInputIpcClient(std::string socket_path)
    : socket_path_(std::move(socket_path)) {}

TextInputIpcClient::~TextInputIpcClient() { Disconnect(); }

TextInputIpcClient TextInputIpcClient::FromEnv() {
  const char* path = std::getenv("SNAILXR_TEXT_INPUT_SOCKET");
  if (path == nullptr || path[0] == '\0') {
    return TextInputIpcClient{};
  }
  return TextInputIpcClient{std::string(path)};
}

void TextInputIpcClient::Disconnect() {
  if (fd_ >= 0) {
    ::close(fd_);
    fd_ = -1;
  }
  rx_buf_.clear();
}

bool TextInputIpcClient::EnsureConnected() {
  if (socket_path_.empty()) {
    return false;
  }
  if (fd_ >= 0) {
    return true;
  }
  const std::uint64_t now = MonotonicNs();
  if (next_connect_retry_ns_ != 0 && now < next_connect_retry_ns_) {
    return false;
  }
  struct sockaddr_un addr {};
  if (socket_path_.size() >= sizeof(addr.sun_path)) {
    next_connect_retry_ns_ = now + kReconnectBackoffNs;
    return false;
  }
  const int fd = ::socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
  if (fd < 0) {
    next_connect_retry_ns_ = now + kReconnectBackoffNs;
    return false;
  }
  addr.sun_family = AF_UNIX;
  std::memcpy(addr.sun_path, socket_path_.data(), socket_path_.size() + 1);
  if (::connect(fd, reinterpret_cast<const struct sockaddr*>(&addr),
                sizeof(addr)) != 0) {
    ::close(fd);
    next_connect_retry_ns_ = now + kReconnectBackoffNs;
    return false;
  }
  fd_ = fd;
  next_connect_retry_ns_ = 0;
  std::fprintf(stderr, "  [vr-keyboard] connected to SnailXR text input IPC (%s)\n",
               socket_path_.c_str());
  return true;
}

bool TextInputIpcClient::SendBytes(const std::vector<std::uint8_t>& bytes) {
  if (!EnsureConnected()) {
    return false;
  }
  std::size_t sent = 0;
  while (sent < bytes.size()) {
    const ssize_t n = ::send(fd_, bytes.data() + sent, bytes.size() - sent,
                             MSG_NOSIGNAL);
    if (n > 0) {
      sent += static_cast<std::size_t>(n);
    } else if (n < 0 && errno == EINTR) {
      continue;
    } else {
      Disconnect();
      next_connect_retry_ns_ = MonotonicNs() + kReconnectBackoffNs;
      return false;
    }
  }
  return true;
}

void TextInputIpcClient::SendOpen(std::uint32_t session_id, bool multiline,
                                  bool password,
                                  std::string_view initial_text) {
  if (SendBytes(EncodeTextInputOpen(session_id, multiline, password,
                                    initial_text))) {
    std::fprintf(stderr,
                 "  [vr-keyboard] requested SnailXR keyboard open session=%u "
                 "multiline=%d password=%d\n",
                 session_id, multiline ? 1 : 0, password ? 1 : 0);
  }
}

void TextInputIpcClient::SendSync(std::uint32_t session_id,
                                  std::string_view text) {
  (void)SendBytes(EncodeTextInputSync(session_id, text));
}

void TextInputIpcClient::SendClose(std::uint32_t session_id) {
  if (fd_ < 0) {
    return;
  }
  (void)SendBytes(EncodeTextInputClose(session_id));
}

void TextInputIpcClient::Poll(
    const std::function<void(const TextInputIncoming&)>& on_event) {
  if (!EnsureConnected()) {
    return;
  }
  std::uint8_t chunk[1024];
  while (true) {
    const ssize_t n = ::recv(fd_, chunk, sizeof(chunk), 0);
    if (n > 0) {
      rx_buf_.insert(rx_buf_.end(), chunk, chunk + n);
      if (rx_buf_.size() > (kTextInputHeaderBytes + kTextInputMaxUtf8Bytes) * 8) {
        Disconnect();
        return;
      }
    } else if (n == 0) {
      Disconnect();
      return;
    } else if (errno == EAGAIN || errno == EWOULDBLOCK) {
      break;
    } else if (errno == EINTR) {
      continue;
    } else {
      Disconnect();
      return;
    }
  }
  TextInputIncoming msg;
  bool malformed = false;
  while (DecodeTextInputIncoming(&rx_buf_, &msg, &malformed)) {
    if (on_event) {
      on_event(msg);
    }
  }
  if (malformed) {
    Disconnect();
  }
}

}  // namespace snailxr::roblox
