// Forked from services/pk-maker-cpp (not linked), PLAN §4: only base64, HMAC
// and the Kalshi request signer. No secp256k1 / keccak / EIP-712 — cmb places
// no Polymarket orders in this build.
#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <vector>

namespace cmb::crypto {

std::string base64_encode(const std::uint8_t* data, std::size_t size, bool url_safe);
bool base64_decode(std::string_view text, std::vector<std::uint8_t>& out, bool url_safe);

using Hmac32 = std::array<std::uint8_t, 32>;
Hmac32 hmac_sha256(const std::vector<std::uint8_t>& key, std::string_view message) noexcept;
// An HMAC fed in parts, so headers are signed without joining the message.
class HmacSha256 final {
 public:
  explicit HmacSha256(const std::vector<std::uint8_t>& key);
  ~HmacSha256();
  HmacSha256(const HmacSha256&) = delete;
  HmacSha256& operator=(const HmacSha256&) = delete;
  void begin() noexcept;
  void update(std::string_view part) noexcept;
  Hmac32 finish() noexcept;

 private:
  struct State;
  std::unique_ptr<State> state_;
};

// Kalshi signs `timestamp_ms + METHOD + path` (no query): RSA-PSS (SHA-256, salt =
// digest length) for an RSA key, Ed25519 for an Ed25519 key; base64.
class KalshiSigner final {
 public:
  KalshiSigner();
  ~KalshiSigner();
  KalshiSigner(const KalshiSigner&) = delete;
  KalshiSigner& operator=(const KalshiSigner&) = delete;

  bool load_pem(std::string_view key_id, std::string_view pem, std::string& error);
  [[nodiscard]] const std::string& key_id() const noexcept { return key_id_; }
  [[nodiscard]] bool loaded() const noexcept { return key_ != nullptr; }
  [[nodiscard]] bool is_ed25519() const noexcept { return ed25519_; }
  // Empty on failure.
  [[nodiscard]] std::string sign(std::string_view message) const;
  // KALSHI-ACCESS-* header lines (no trailing CRLF on the last).
  [[nodiscard]] std::string headers(std::int64_t timestamp_ms, std::string_view method, std::string_view path) const;
  // Verifies with the key's public half (tests).
  [[nodiscard]] bool verify(std::string_view message, std::string_view signature_b64) const;

 private:
  struct KeyDeleter {
    void operator()(void* key) const noexcept;
  };
  std::unique_ptr<void, KeyDeleter> key_;
  std::string key_id_;
  bool ed25519_ = false;
};

}  // namespace cmb::crypto
