class Opencv < Formula
  desc "Open source computer vision library"
  homepage "https://opencv.org/"
  license "Apache-2.0"
  revision 1
  compatibility_version 3

  stable do
    url "https://github.com/opencv/opencv/archive/refs/tags/5.1.0.tar.gz"
    sha256 "638c1dae7e37e45afea21aa217dc667ad7cf57acc66cdf652c074f1e0e5ad6d2"

    resource "contrib" do
      url "https://github.com/opencv/opencv_contrib/archive/refs/tags/5.1.0.tar.gz"
      sha256 "6aee68285f0e7b7bf77d3656bc6568820c6f15704860fc0922def357d40ebeff"

      livecheck do
        formula :parent
      end
    end
  end

  livecheck do
    url :stable
    regex(/^v?(\d+(?:\.\d+)+)$/i)
  end

  head do
    # Use the fetched checkout for the keg version. GitHub's branch tip can
    # advance between the parent installer and the long-running build process.
    url "https://github.com/opencv/opencv.git", using: :git, branch: "5.x"

    resource "contrib" do
      url "https://github.com/opencv/opencv_contrib.git", branch: "5.x"
    end

    depends_on "nyamiiko/tools/libavif"
  end

  depends_on "cmake" => :build
  depends_on "pkgconf" => :build
  depends_on "python-setuptools" => :build
  depends_on "abseil"
  depends_on "ceres-solver"
  depends_on "eigen"
  depends_on "ffmpeg"
  depends_on "fmt"
  depends_on "freetype"
  depends_on "gflags"
  depends_on "glog"
  depends_on "harfbuzz"
  depends_on "jpeg-turbo"
  depends_on "jsoncpp"
  depends_on "libpng"
  depends_on "libtiff"
  depends_on "numpy"
  depends_on "openblas"
  depends_on "openexr"
  depends_on "openjpeg"
  depends_on "openvino"
  depends_on "protobuf"
  depends_on "python@3.14" => :optional
  depends_on "python@3.15"
  depends_on "scnlib"
  depends_on "tbb"
  depends_on "tesseract"
  depends_on "vtk"
  depends_on "webp"

  on_macos do
    depends_on "glew"
    depends_on "imath"
    depends_on "libarchive"
  end

  on_linux do
    depends_on "cairo"
    depends_on "gdk-pixbuf"
    depends_on "glib"
    depends_on "gtk+3"
    depends_on "zlib-ng-compat"
  end

  def install
    resource("contrib").stage buildpath/"opencv_contrib"

    # Avoid Accelerate.framework
    ENV["OpenBLAS_HOME"] = formula_opt_prefix("openblas")

    # Remove bundled libraries to make sure formula dependencies are used
    libdirs = %w[ffmpeg harfbuzz libjasper libjpeg-turbo libpng libtiff libwebp openjpeg protobuf tbb zlib]
    libdirs.each { |l| rm_r(buildpath/"3rdparty"/l) }

    # Keep contrib freetype's HarfBuzz lookup from dropping imgproc's harfbuzz-raster dependency.
    # Issue ref: https://github.com/opencv/opencv/issues/29458
    inreplace "opencv_contrib/modules/freetype/CMakeLists.txt", "HARFBUZZ", "FT_HARFBUZZ"

    if build.stable?
      # VTK 9.6 stopped transitively including <iostream>;
      # viz uses std::cout/endl directly.
      # PR refs: https://github.com/opencv/opencv_contrib/pull/4085
      inreplace "opencv_contrib/modules/viz/src/vtk/vtkVizInteractorStyle.cpp" do |s|
        s.sub! '#include "../precomp.hpp"', "#include <iostream>\n\\0"
        s.gsub!(/^(\s*)std::cout (<<.* )endl;$/, "\\1std::cout \\2std::endl;")
      end
      inreplace "opencv_contrib/modules/viz/src/widget.cpp", '#include "precomp.hpp"', "#include <iostream>\n\\0"
    end
    args = %W[
      -DCMAKE_CXX_STANDARD=17
      -DCMAKE_OSX_DEPLOYMENT_TARGET=
      -DBUILD_HARFBUZZ=OFF
      -DBUILD_JASPER=OFF
      -DBUILD_JPEG=OFF
      -DBUILD_OPENEXR=OFF
      -DBUILD_OPENJPEG=OFF
      -DBUILD_PERF_TESTS=OFF
      -DBUILD_PNG=OFF
      -DBUILD_PROTOBUF=OFF
      -DBUILD_TBB=OFF
      -DBUILD_TESTS=OFF
      -DBUILD_TIFF=OFF
      -DBUILD_WEBP=OFF
      -DBUILD_ZLIB=OFF
      -DBUILD_opencv_hdf=OFF
      -DBUILD_opencv_java=OFF
      -DBUILD_opencv_text=ON
      -DOPENCV_ENABLE_NONFREE=ON
      -DOPENCV_EXTRA_MODULES_PATH=#{buildpath}/opencv_contrib/modules
      -DOPENCV_GENERATE_PKGCONFIG=ON
      -DPROTOBUF_UPDATE_FILES=ON
      -DWITH_1394=OFF
      -DWITH_CUDA=OFF
      -DWITH_EIGEN=ON
      -DWITH_FFMPEG=ON
      -DWITH_GPHOTO2=OFF
      -DWITH_GSTREAMER=OFF
      -DWITH_JASPER=OFF
      -DWITH_OPENEXR=ON
      -DWITH_OPENGL=OFF
      -DWITH_OPENVINO=ON
      -DWITH_QT=OFF
      -DWITH_TBB=ON
      -DWITH_VTK=ON
      -DBUILD_opencv_python2=OFF
      -DBUILD_opencv_python3=ON
      -DPYTHON3_EXECUTABLE=#{Formula["python@3.15"].opt_bin}/python3.15
    ]

    args += if OS.mac?
      # Requires closed-source, pre-built Orbbec SDK on macOS
      ["-DWITH_OBSENSOR=OFF"]
    else
      # Disable precompiled headers and force opencv to use brewed libraries on Linux
      %W[
        -DENABLE_PRECOMPILED_HEADERS=OFF
        -DJPEG_LIBRARY=#{formula_opt_lib("jpeg-turbo")}/libjpeg.so
        -DOpenBLAS_LIB=#{formula_opt_lib("openblas")}/libopenblas.so
        -DOPENEXR_ILMIMF_LIBRARY=#{formula_opt_lib("openexr")}/libIlmImf.so
        -DOPENEXR_ILMTHREAD_LIBRARY=#{formula_opt_lib("openexr")}/libIlmThread.so
        -DPNG_LIBRARY=#{formula_opt_lib("libpng")}/libpng.so
        -DPROTOBUF_LIBRARY=#{formula_opt_lib("protobuf")}/libprotobuf.so
        -DPROTOBUF_INCLUDE_DIR=#{formula_opt_include("protobuf")}
        -DPROTOBUF_PROTOC_EXECUTABLE=#{formula_opt_bin("protobuf")}/protoc
        -DTIFF_LIBRARY=#{formula_opt_lib("libtiff")}/libtiff.so
        -DWITH_V4L=OFF
        -DZLIB_LIBRARY=#{formula_opt_lib("zlib-ng-compat")}/libz.so
      ]
    end

    # Ref: https://github.com/opencv/opencv/wiki/CPU-optimizations-build-options
    ENV.runtime_cpu_detection

    system "cmake", "-S", ".", "-B", "build_shared", *args, *std_cmake_args
    inreplace "build_shared/modules/core/version_string.inc", "#{Superenv.shims_path}/", ""
    system "cmake", "--build", "build_shared"
    system "cmake", "--install", "build_shared"

    if build.with? "python@3.14"
      # Clear cached interpreter, headers, NumPy path and install directory.
      system "cmake", "-U", "PYTHON*", "-U", "Python*", "-S", ".", "-B", "build_shared", *args,
                      "-DPYTHON3_EXECUTABLE=#{Formula["python@3.14"].opt_bin}/python3.14", *std_cmake_args
      inreplace "build_shared/modules/core/version_string.inc", "#{Superenv.shims_path}/", "", audit_result: false
      system "cmake", "--build", "build_shared"
      system "cmake", "--install", "build_shared"
    end

    system "cmake", "-S", ".", "-B", "build_static", *args, *std_cmake_args, "-DBUILD_SHARED_LIBS=OFF"
    inreplace "build_static/modules/core/version_string.inc", "#{Superenv.shims_path}/", ""
    system "cmake", "--build", "build_static"
    lib.install buildpath.glob("build_static/{lib,3rdparty/**}/*.a")

    # Prevent dependents from using fragile Cellar paths
    inreplace lib/"pkgconfig/opencv#{build.head? ? 5 : version.major}.pc", prefix, opt_prefix
  end

  test do
    (testpath/"test.cpp").write <<~CPP
      #include <opencv2/core.hpp>
      #include <opencv2/imgcodecs.hpp>
      #include <opencv2/opencv.hpp>
      #include <iostream>
      int main() {
        std::cout << CV_VERSION << std::endl;
        cv::Mat img = cv::imread("#{test_fixtures("test.jpg")}", cv::IMREAD_COLOR);
        if (img.empty()) {
          std::cerr << "Could not read test.jpg fixture" << std::endl;
          return 1;
        }
        return 0;
      }
    CPP
    system ENV.cxx, "-std=c++17", "test.cpp", "-I#{include}/opencv#{build.head? ? 5 : version.major}", "-o", "test",
                    "-L#{lib}", "-lopencv_core", "-lopencv_imgcodecs"
    cpp_version = shell_output("./test").strip
    if build.head?
      assert_match(/^5\./, cpp_version)
    else
      assert_equal version.to_s, cpp_version
    end

    # The test below seems to time out on Intel macOS.
    return if OS.mac? && Hardware::CPU.intel?

    python_versions = ["3.15"]
    python_versions << "3.14" if build.with? "python@3.14"
    python_versions.each do |python_version|
      python = Formula["python@#{python_version}"].opt_bin/"python#{python_version}"
      ENV["PYTHONPATH"] = (lib/"python#{python_version}/site-packages").to_s
      script = "import cv2, numpy as np; a = np.arange(12, dtype=np.uint8).reshape(2, 2, 3); " \
               "ok, b = cv2.imencode(\".png\", a); " \
               "assert ok and np.array_equal(a, cv2.imdecode(b, cv2.IMREAD_UNCHANGED)); print(cv2.__version__)"
      output = shell_output("#{python} -c '#{script}'")
      if build.head?
        assert_match(/^5\./, output.chomp)
      else
        assert_equal version.to_s, output.chomp
      end
    end
  end
end
