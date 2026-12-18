cmake_minimum_required(VERSION 3.16)
project(saku_zypp_bridge LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_POSITION_INDEPENDENT_CODE ON)

add_library(saku_zypp_bridge STATIC src/saku_zypp.cpp)
target_include_directories(saku_zypp_bridge PUBLIC include)

find_package(PkgConfig QUIET)
if(PkgConfig_FOUND)
    pkg_check_modules(ZYPP QUIET IMPORTED_TARGET libzypp)
endif()

if(ZYPP_FOUND)
    target_link_libraries(saku_zypp_bridge PUBLIC PkgConfig::ZYPP)
else()
    find_path(ZYPP_INCLUDE_DIR NAMES zypp/ZYppFactory.h)
    find_library(ZYPP_LIBRARY NAMES zypp)

    if(NOT ZYPP_INCLUDE_DIR OR NOT ZYPP_LIBRARY)
        message(FATAL_ERROR
            "libzypp development files were not found.\n"
            "Install them first, for example: sudo zypper install libzypp-devel")
    endif()

    target_include_directories(saku_zypp_bridge PUBLIC ${ZYPP_INCLUDE_DIR})
    target_link_libraries(saku_zypp_bridge PUBLIC ${ZYPP_LIBRARY})
endif()

target_compile_definitions(saku_zypp_bridge PRIVATE SAKU_HAVE_ZYPP=1)

install(TARGETS saku_zypp_bridge ARCHIVE DESTINATION lib)
install(DIRECTORY include/ DESTINATION include)
