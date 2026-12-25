@echo off
call "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat" >nul
cd /d %~dp0
rem BC7ENC: the folder of the source of bc7enc_rdo, see tools/rebuild/README.md
if "%BC7ENC%"=="" (echo Set BC7ENC to the folder of bc7enc_rdo first.& exit /b 1)
set S=%BC7ENC%
cl /nologo /O2 /EHsc /std:c++17 /DNOMINMAX /DBCERT_MAIN /I%S% bcert.cpp %S%\ert.cpp %S%\rgbcx.cpp %S%\bc7decomp.cpp /Fe:bcert.exe || exit /b 1
cl /nologo /O2 /EHsc /std:c++17 /DNOMINMAX /LD /I%S% bcert.cpp %S%\ert.cpp %S%\rgbcx.cpp %S%\bc7decomp.cpp /Fe:bcert.dll || exit /b 1
