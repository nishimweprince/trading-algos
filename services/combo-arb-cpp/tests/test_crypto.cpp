#include <openssl/evp.h>
#include <openssl/pem.h>

#include <string>

#include "check.hpp"
#include "cmb/common/crypto.hpp"

using namespace cmb;
using namespace cmb::crypto;
using cmb::test::require;
using cmb::test::require_eq;

namespace {
std::string pem_of(EVP_PKEY* key) {
  BIO* bio = BIO_new(BIO_s_mem());
  PEM_write_bio_PrivateKey(bio, key, nullptr, nullptr, 0, nullptr, nullptr);
  char* data = nullptr;
  const long n = BIO_get_mem_data(bio, &data);
  std::string out(data, static_cast<std::size_t>(n));
  BIO_free(bio);
  return out;
}
}  // namespace

CMB_TEST(kalshi_rsa_pss_and_ed25519) {
  for (const bool ed : {false, true}) {
    EVP_PKEY* key = ed ? EVP_PKEY_Q_keygen(nullptr, nullptr, "ED25519") : EVP_PKEY_Q_keygen(nullptr, nullptr, "RSA", size_t{2048});
    require(key != nullptr, "keygen");
    const std::string pem = pem_of(key);
    EVP_PKEY_free(key);
    KalshiSigner signer;
    std::string error;
    require(signer.load_pem("key-id", pem, error), "pem loads");
    require(signer.is_ed25519() == ed, "key type");
    const std::string message = "1761500000000GET/trade-api/ws/v2";
    const std::string sig = signer.sign(message);
    require(!sig.empty() && signer.verify(message, sig), "signature verifies");
    require(!signer.verify(message + "x", sig), "tampered message fails");
    const std::string headers = signer.headers(1'761'500'000'000, "GET", "/trade-api/ws/v2?x=1");
    require(headers.find("KALSHI-ACCESS-KEY: key-id\r\n") == 0, "key header");
    require(headers.find("KALSHI-ACCESS-TIMESTAMP: 1761500000000") != std::string::npos, "timestamp header");
    const auto at = headers.find("KALSHI-ACCESS-SIGNATURE: ") + 25;
    const auto sig_header = headers.substr(at, headers.find("\r\n", at) - at);
    require(signer.verify(message, sig_header), "header signs the path without the query");
  }
  KalshiSigner bad;
  std::string error;
  require(!bad.load_pem("k", "not a pem", error), "garbage refused");
}

CMB_TEST(base64_and_hmac_known_answers) {
  const std::string text = "hello";
  require_eq(base64_encode(reinterpret_cast<const std::uint8_t*>(text.data()), text.size(), false), std::string("aGVsbG8="),
             "base64");
  std::vector<std::uint8_t> out;
  require(base64_decode("aGVsbG8", out, true) && std::string(out.begin(), out.end()) == "hello", "unpadded url-safe");
  // RFC 4231 test case 2.
  const std::string k = "Jefe";
  const auto mac = hmac_sha256(std::vector<std::uint8_t>(k.begin(), k.end()), "what do ya want for nothing?");
  require_eq(base64_encode(mac.data(), mac.size(), false), std::string("W9zBRr9gdU5qBCQmCJV1x1oAPwidJzmDnexYuWTsOEM="),
             "HMAC-SHA256 RFC 4231 #2");
}
