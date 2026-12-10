class Webp < Formula
  desc "Image format providing lossless and lossy compression for web images"
  homepage "https://developers.google.com/speed/webp/"
  license "BSD-3-Clause"
  compatibility_version 1

  head "https://chromium.googlesource.com/webm/libwebp.git", branch: "main"

  depends_on "cmake" => :build
  depends_on "giflib"
  depends_on "jpeg-turbo"
  depends_on "libpng"

  deny_network_access!

  def install
    inreplace "CMakeLists.txt",
              "project(WebP C)",
              "project(WebP C)\n\ninclude(CheckCCompilerFlag)"

    args = %W[
      -DCMAKE_INSTALL_RPATH=#{rpath}
      -DCMAKE_DISABLE_FIND_PACKAGE_TIFF=ON
    ]
    system "cmake", "-S", ".", "-B", "build", *std_cmake_args, "-DBUILD_SHARED_LIBS=ON", *args
    system "cmake", "--build", "build"
    system "cmake", "--install", "build"
    system "cmake", "-S", ".", "-B", "static", *std_cmake_args, "-DBUILD_SHARED_LIBS=OFF", *args
    system "cmake", "--build", "static"
    lib.install buildpath.glob("static/*.a")

    # Avoid rebuilding dependents that hard-code the prefix.
    inreplace (lib/"pkgconfig").glob("*.pc"), prefix, opt_prefix
  end

  test do
    system bin/"cwebp", test_fixtures("test.png"), "-o", "webp_test.png"
    system bin/"dwebp", "webp_test.png", "-o", "webp_test.webp"
    assert_path_exists testpath/"webp_test.webp"
  end
end
