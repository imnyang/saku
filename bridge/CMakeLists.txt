cmake_minimum_required(VERSION 3.16)
project(saku_zypp_bridge LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

add_library(saku_zypp_bridge STATIC
    src/saku_zypp.cpp
    src/saku_zypp_services.cpp
    src/saku_zypp_system.cpp
)
target_include_directories(saku_zypp_bridge PUBLIC include)

find_package(PkgConfig QUIET)
if(PkgConfig_FOUND)
    pkg_check_modules(ZYPP QUIET IMPORTED_TARGET libzypp)
endif()

if(ZYPP_FOUND)
    target_link_libraries(saku_zypp_bridge PRIVATE PkgConfig::ZYPP)
else()
    find_path(ZYPP_INCLUDE_DIR NAMES zypp/ZYppFactory.h)
    find_library(ZYPP_LIBRARY NAMES zypp)

    if(NOT ZYPP_INCLUDE_DIR OR NOT ZYPP_LIBRARY)
        message(FATAL_ERROR
            "libzypp development files were not found.\n"
            "Install them first, for example: sudo zypper install libzypp-devel")
    endif()

    target_include_directories(saku_zypp_bridge PRIVATE ${ZYPP_INCLUDE_DIR})
    target_link_libraries(saku_zypp_bridge PRIVATE ${ZYPP_LIBRARY})
endif()

if(CMAKE_CXX_COMPILER_ID MATCHES "GNU|Clang")
    target_compile_options(saku_zypp_bridge PRIVATE -Wall -Wextra -Wpedantic)
endif()

install(TARGETS saku_zypp_bridge ARCHIVE DESTINATION lib)
install(DIRECTORY include/ DESTINATION include)
