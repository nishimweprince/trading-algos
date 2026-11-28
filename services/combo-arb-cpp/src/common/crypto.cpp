// Forked from services/pk-maker-cpp (not linked), PLAN §4.
#include "cmb/common/crypto.hpp"

#include <openssl/bio.h>
#include <openssl/core_names.h>
#include <openssl/evp.h>
#include <openssl/hmac.h>
#include <openssl/pem.h>
#include <openssl/rsa.h>

#include <cstring>

namespace cmb::crypto {

std::string base64_encode(const std::uint8_t* data, std::size_t size, bool url_safe) {
  std::string out(4 * ((size + 2) / 3), '\0');
  const int n = EVP_EncodeBlock(reinterpret_cast<unsigned char*>(out.data()), data, static_cast<int>(size));
  out.resize(static_cast<std::size_t>(n));
  if (url_safe)
    for (auto& c : out) c = c == '+' ? '-' : c == '/' ? '_' : c;
  return out;
}

bool base64_decode(std::string_view text, std::vector<std::uint8_t>& out, bool url_safe) {
  std::string s(text);
  if (url_safe)
    for (auto& c : s) c = c == '-' ? '+' : c == '_' ? '/' : c;
  while (s.size() % 4 != 0) s.push_back('=');
  out.assign(3 * s.size() / 4, 0);
  const int n = EVP_DecodeBlock(out.data(), reinterpret_cast<const unsigned char*>(s.data()), static_cast<int>(s.size()));
  if (n < 0) return false;
  std::size_t pad = 0;
  if (!s.empty() && s.back() == '=') ++pad;
  if (s.size() > 1 && s[s.size() - 2] == '=') ++pad;
  out.resize(static_cast<std::size_t>(n) - pad);
  return true;
}

Hmac32 hmac_sha256(const std::vector<std::uint8_t>& key, std::string_view message) noexcept {
  Hmac32 out{};
  unsigned int len = 0;
  HMAC(EVP_sha256(), key.data(), static_cast<int>(key.size()), reinterpret_cast<const unsigned char*>(message.data()),
       message.size(), out.data(), &len);
  return out;
}

struct HmacSha256::State {
  EVP_MAC* mac = nullptr;
  EVP_MAC_CTX* base = nullptr;
  EVP_MAC_CTX* work = nullptr;
};

HmacSha256::HmacSha256(const std::vector<std::uint8_t>& key) : state_(std::make_unique<State>()) {
  state_->mac = EVP_MAC_fetch(nullptr, "HMAC", nullptr);
  state_->base = EVP_MAC_CTX_new(state_->mac);
  char digest[] = "SHA256";
  OSSL_PARAM params[] = {OSSL_PARAM_construct_utf8_string(OSSL_MAC_PARAM_DIGEST, digest, 0), OSSL_PARAM_construct_end()};
  EVP_MAC_init(state_->base, key.data(), key.size(), params);
}

HmacSha256::~HmacSha256() {
  EVP_MAC_CTX_free(state_->work);
  EVP_MAC_CTX_free(state_->base);
  EVP_MAC_free(state_->mac);
}

void HmacSha256::begin() noexcept {
  EVP_MAC_CTX_free(state_->work);
  state_->work = EVP_MAC_CTX_dup(state_->base);
}

void HmacSha256::update(std::string_view part) noexcept {
  EVP_MAC_update(state_->work, reinterpret_cast<const unsigned char*>(part.data()), part.size());
}

Hmac32 HmacSha256::finish() noexcept {
  Hmac32 out{};
  std::size_t len = 0;
  EVP_MAC_final(state_->work, out.data(), &len, out.size());
  return out;
}

void KalshiSigner::KeyDeleter::operator()(void* key) const noexcept { EVP_PKEY_free(static_cast<EVP_PKEY*>(key)); }

KalshiSigner::KalshiSigner() = default;
KalshiSigner::~KalshiSigner() = default;

bool KalshiSigner::load_pem(std::string_view key_id, std::string_view pem, std::string& error) {
  BIO* bio = BIO_new_mem_buf(pem.data(), static_cast<int>(pem.size()));
  EVP_PKEY* key = PEM_read_bio_PrivateKey(bio, nullptr, nullptr, nullptr);
  BIO_free(bio);
  if (key == nullptr) {
    error = "KALSHI private key is not a PEM RSA or Ed25519 key";
    return false;
  }
  const int id = EVP_PKEY_get_base_id(key);
  if (id != EVP_PKEY_RSA && id != EVP_PKEY_ED25519) {
    EVP_PKEY_free(key);
    error = "KALSHI private key must be RSA or Ed25519";
    return false;
  }
  ed25519_ = id == EVP_PKEY_ED25519;
  key_.reset(key);
  key_id_ = std::string(key_id);
  return true;
}

std::string KalshiSigner::sign(std::string_view message) const {
  if (!key_) return {};
  auto* key = static_cast<EVP_PKEY*>(key_.get());
  EVP_MD_CTX* md = EVP_MD_CTX_new();
  EVP_PKEY_CTX* pctx = nullptr;
  std::string out;
  if (EVP_DigestSignInit(md, &pctx, ed25519_ ? nullptr : EVP_sha256(), nullptr, key) == 1) {
    bool ok = true;
    if (!ed25519_) {
      ok = EVP_PKEY_CTX_set_rsa_padding(pctx, RSA_PKCS1_PSS_PADDING) == 1 &&
           EVP_PKEY_CTX_set_rsa_pss_saltlen(pctx, RSA_PSS_SALTLEN_DIGEST) == 1;
    }
    std::size_t len = 0;
    const auto* msg = reinterpret_cast<const unsigned char*>(message.data());
    if (ok && EVP_DigestSign(md, nullptr, &len, msg, message.size()) == 1) {
      std::vector<std::uint8_t> signature(len);
      if (EVP_DigestSign(md, signature.data(), &len, msg, message.size()) == 1)
        out = base64_encode(signature.data(), len, false);
    }
  }
  EVP_MD_CTX_free(md);
  return out;
}

bool KalshiSigner::verify(std::string_view message, std::string_view signature_b64) const {
  if (!key_) return false;
  std::vector<std::uint8_t> signature;
  if (!base64_decode(signature_b64, signature, false)) return false;
  auto* key = static_cast<EVP_PKEY*>(key_.get());
  EVP_MD_CTX* md = EVP_MD_CTX_new();
  EVP_PKEY_CTX* pctx = nullptr;
  bool ok = EVP_DigestVerifyInit(md, &pctx, ed25519_ ? nullptr : EVP_sha256(), nullptr, key) == 1;
  if (ok && !ed25519_)
    ok = EVP_PKEY_CTX_set_rsa_padding(pctx, RSA_PKCS1_PSS_PADDING) == 1 &&
         EVP_PKEY_CTX_set_rsa_pss_saltlen(pctx, RSA_PSS_SALTLEN_DIGEST) == 1;
  ok = ok && EVP_DigestVerify(md, signature.data(), signature.size(), reinterpret_cast<const unsigned char*>(message.data()),
                              message.size()) == 1;
  EVP_MD_CTX_free(md);
  return ok;
}

std::string KalshiSigner::headers(std::int64_t timestamp_ms, std::string_view method, std::string_view path) const {
  const auto query = path.find('?');
  if (query != std::string_view::npos) path = path.substr(0, query);
  const std::string ts = std::to_string(timestamp_ms);
  std::string message = ts;
  message.append(method).append(path);
  std::string out = "KALSHI-ACCESS-KEY: " + key_id_ + "\r\nKALSHI-ACCESS-SIGNATURE: " + sign(message) +
                    "\r\nKALSHI-ACCESS-TIMESTAMP: " + ts;
  return out;
}

}  // namespace cmb::crypto
