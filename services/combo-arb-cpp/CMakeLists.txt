cmake_minimum_required(VERSION 3.25)
project(combo_arb_cpp VERSION 0.1.0 LANGUAGES C CXX)

option(CMB_ENABLE_SANITIZERS "Enable ASan and UBSan" OFF)
option(CMB_BUILD_TESTS "Build tests" ON)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

find_package(Threads REQUIRED)
find_package(OpenSSL 3.0 REQUIRED)

# HiGHS (MIT) for the LP/MILP: pinned tag, static, nothing but the library.
# A GIT fetch, not a tarball: hosts and CI reach github.com over git.
include(FetchContent)
set(BUILD_SHARED_LIBS OFF CACHE BOOL "" FORCE)
set(BUILD_TESTING OFF CACHE BOOL "" FORCE)
set(BUILD_EXAMPLES OFF CACHE BOOL "" FORCE)
set(FAST_BUILD ON CACHE BOOL "" FORCE)
set(ZLIB OFF CACHE BOOL "" FORCE)
set(PYTHON_BUILD_SETUP OFF CACHE BOOL "" FORCE)
FetchContent_Declare(highs
  GIT_REPOSITORY https://github.com/ERGO-Code/HiGHS.git
  GIT_TAG v1.11.0
  GIT_SHALLOW TRUE)
FetchContent_MakeAvailable(highs)
# zlib (recordings, raw store) is found after HiGHS so HiGHS keeps its MPS gzip reader off.
find_package(ZLIB REQUIRED)
# Third-party headers: our -Werror flags must not apply to them.
get_target_property(HIGHS_INC highs INTERFACE_INCLUDE_DIRECTORIES)
set_target_properties(highs PROPERTIES INTERFACE_SYSTEM_INCLUDE_DIRECTORIES "${HIGHS_INC}")

set(CMB_WARNINGS -Wall -Wextra -Wconversion -Wshadow -Werror)

file(GLOB_RECURSE CMB_SOURCES CONFIGURE_DEPENDS ${CMAKE_CURRENT_SOURCE_DIR}/src/*.cpp)
add_library(cmb_core ${CMB_SOURCES})
target_include_directories(cmb_core PUBLIC include)
target_link_libraries(cmb_core PUBLIC Threads::Threads OpenSSL::SSL OpenSSL::Crypto highs::highs ZLIB::ZLIB)
target_compile_options(cmb_core PRIVATE ${CMB_WARNINGS})

if(CMB_ENABLE_SANITIZERS)
  target_compile_options(cmb_core PUBLIC -fsanitize=address,undefined -fno-omit-frame-pointer)
  target_link_options(cmb_core PUBLIC -fsanitize=address,undefined)
endif()

foreach(app cmb_replay cmb_catalog cmb_poly cmb_kalshi cmb_check cmb_histcheck)
  if(EXISTS ${CMAKE_CURRENT_SOURCE_DIR}/apps/${app}.cpp)
    add_executable(${app} apps/${app}.cpp)
    target_link_libraries(${app} PRIVATE cmb_core)
    target_compile_options(${app} PRIVATE ${CMB_WARNINGS})
    install(TARGETS ${app} RUNTIME DESTINATION bin)
  endif()
endforeach()

if(CMB_BUILD_TESTS)
  enable_testing()
  file(GLOB CMB_TEST_SOURCES CONFIGURE_DEPENDS ${CMAKE_CURRENT_SOURCE_DIR}/tests/test_*.cpp ${CMAKE_CURRENT_SOURCE_DIR}/tests/main_tests.cpp)
  add_executable(cmb-tests ${CMB_TEST_SOURCES})
  target_include_directories(cmb-tests PRIVATE tests)
  target_link_libraries(cmb-tests PRIVATE cmb_core)
  target_compile_options(cmb-tests PRIVATE ${CMB_WARNINGS})
  add_test(NAME cmb-tests COMMAND cmb-tests ${CMAKE_CURRENT_SOURCE_DIR}/tests/fixtures)
  if(EXISTS ${CMAKE_CURRENT_SOURCE_DIR}/tests/bench_main.cpp)
    add_executable(cmb-bench tests/bench_main.cpp)
    target_link_libraries(cmb-bench PRIVATE cmb_core)
    target_compile_options(cmb-bench PRIVATE ${CMB_WARNINGS})
  endif()
endif()
